//! Graph-value-aware heterogeneous Effect planning and executable CPU→GPU
//! handoff preparation.
//!
//! This Module derives every dispatch, transfer, completion dependency, and
//! release directly from one immutable [`crate::CompiledEffectGraph`]. It does
//! not introduce a second semantic graph. The current executable vertical
//! slice accepts a caller-supplied scene-linear Float32 CPU frame, executes an
//! exact plan-driven CPU DAG prefix, and prepares an exact GPU DAG suffix from
//! fused point chains plus admitted joins. Preview/Export scheduling remains
//! outside this Module.

use crate::{
    adjustment::{
        apply_custom_render_op_f32, apply_render_op_f32_controlled, render_op_f32_scratch_frames,
    },
    execution::{
        apply_alpha_mask_f32_region_controlled, combine_alpha_masks_f32_controlled,
        invert_alpha_mask_f32_in_place, matte_mix_f32_controlled,
    },
    lower_effect_graph_node_to_gpu_point_plan, lower_effect_graph_nodes_to_gpu_plan,
    mask_raster::{ControlledMaskRasterError, PreparedMaskRasterSet},
    CompiledEffectGpuPlan, CompiledEffectGraph, EffectColorDomain, EffectExecutionEnvironment,
    EffectExecutionLane, EffectExecutionLaneId, EffectExecutionModes, EffectExecutionSession,
    EffectFrameExtent, EffectGpuPlanBlocker, EffectGraphNodeId, EffectGraphNodeKind,
    EffectProcessingBackend, EffectRenderOp, EffectResourceLifetime, EffectStateModel,
    EffectTemporalInputExtent, EffectWorkingPrecision,
};
use mondrian_core::{types::BlendMode, ColorSpace, WorkingColorSpace};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// Exact representation of one graph value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectValueFormat {
    alpha: mondrian_core::ColorFrameAlpha,
    precision: EffectWorkingPrecision,
    domain: EffectColorDomain,
}

impl EffectValueFormat {
    /// Construct one exact representation.
    pub const fn new(
        precision: EffectWorkingPrecision,
        domain: EffectColorDomain,
        alpha: mondrian_core::ColorFrameAlpha,
    ) -> Self {
        Self { precision, domain, alpha }
    }

    /// Exact relationship between RGB storage and the alpha numeric domain.
    pub const fn alpha(self) -> mondrian_core::ColorFrameAlpha {
        self.alpha
    }

    /// Resolve a newly materialized exact alpha representation.
    pub const fn with_alpha(self, alpha: mondrian_core::ColorFrameAlpha) -> Self {
        Self { alpha, ..self }
    }

    /// Bind the exact RGB domain after a completed stock-OCIO transition.
    pub const fn with_domain(self, domain: EffectColorDomain) -> Self {
        Self { domain, ..self }
    }

    /// Sample representation.
    pub const fn precision(self) -> EffectWorkingPrecision {
        self.precision
    }

    /// Processing domain carried by the samples.
    pub const fn domain(self) -> EffectColorDomain {
        self.domain
    }
}

/// Alpha representation known before execution of a materialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectPlannedAlpha {
    /// The complete value has exactly this association and numeric domain.
    Exact(mondrian_core::ColorFrameAlpha),
    /// The retained provider resolves one of these explicitly admitted formats.
    Negotiated(crate::ColorFrameAlphaFormats),
}

impl EffectPlannedAlpha {
    /// Every actual representation admitted by this plan declaration.
    pub const fn formats(self) -> crate::ColorFrameAlphaFormats {
        match self {
            Self::Exact(alpha) => crate::ColorFrameAlphaFormats::only(alpha),
            Self::Negotiated(formats) => formats,
        }
    }
    /// An exact format, if the producer has already resolved it.
    pub const fn exact(self) -> Option<mondrian_core::ColorFrameAlpha> {
        match self {
            Self::Exact(alpha) => Some(alpha),
            Self::Negotiated(_) => None,
        }
    }
}

/// Complete plan declaration; unresolved association is retained explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectPlannedValueFormat {
    precision: EffectWorkingPrecision,
    domain: EffectColorDomain,
    alpha: EffectPlannedAlpha,
}

impl EffectPlannedValueFormat {
    /// Bind an already resolved actual format.
    pub const fn exact(format: EffectValueFormat) -> Self {
        Self {
            precision: format.precision(),
            domain: format.domain(),
            alpha: EffectPlannedAlpha::Exact(format.alpha()),
        }
    }
    /// Retain a provider-owned association negotiation declaration.
    pub const fn negotiated(
        precision: EffectWorkingPrecision,
        domain: EffectColorDomain,
        formats: crate::ColorFrameAlphaFormats,
    ) -> Self {
        Self {
            precision,
            domain,
            alpha: EffectPlannedAlpha::Negotiated(formats),
        }
    }
    /// Physical sample precision.
    pub const fn precision(self) -> EffectWorkingPrecision {
        self.precision
    }
    /// Exact color/data domain.
    pub const fn domain(self) -> EffectColorDomain {
        self.domain
    }
    /// Exact or negotiated association declaration.
    pub const fn alpha(self) -> EffectPlannedAlpha {
        self.alpha
    }
    /// Fully resolved actual format, or no value while negotiation is pending.
    pub const fn exact_format(self) -> Option<EffectValueFormat> {
        match self.alpha.exact() {
            Some(alpha) => Some(EffectValueFormat::new(self.precision, self.domain, alpha)),
            None => None,
        }
    }
    /// Whether one actual CPU value satisfies this retained producer declaration.
    pub fn admits(self, format: EffectValueFormat) -> bool {
        self.precision == format.precision()
            && self.domain == format.domain()
            && self.alpha.formats().contains(format.alpha())
    }
    fn admits_planned(self, format: Self) -> bool {
        self.precision == format.precision
            && self.domain == format.domain
            && format.alpha.formats().is_subset_of(self.alpha.formats())
    }
}

/// Exact association materialization required at a declared transfer seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectAlphaMaterializationAdmission {
    /// No association interpretation changes across the transfer.
    Preserve,
    /// Materialize normalized straight coverage only if every channel remains
    /// finite and alpha has normalized coverage semantics. Float division uses
    /// execution precision and is not a bitwise reversible representation.
    /// This is a route admission, never a native processor failure or a request
    /// to replay already executed stateful nodes through another graph route.
    FiniteStraightCoverage,
}

/// Exact lane and representation containing one graph value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectValueResidency {
    lane: EffectExecutionLaneId,
    format: EffectPlannedValueFormat,
}

const HETEROGENEOUS_EFFECT_SHAPE_SCHEMA_VERSION: u16 = 2;

/// Opaque, versioned identity of one executable heterogeneous route shape.
///
/// The identity covers the complete dispatch/transfer/release plan, exact
/// lane and value formats, and executable operation kinds. Authored parameter
/// values and frame extent are deliberately excluded so preflight can admit a
/// shape once and bind bounded per-frame values and extents later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HeterogeneousEffectShapeIdentity([u8; 32]);

impl HeterogeneousEffectShapeIdentity {
    /// Canonical digest bytes for ledgers that bind this identity into a
    /// larger attempt contract.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl EffectValueResidency {
    /// Construct one exact residency.
    pub const fn new(lane: EffectExecutionLaneId, format: EffectValueFormat) -> Self {
        Self {
            lane,
            format: EffectPlannedValueFormat::exact(format),
        }
    }

    /// Construct a residency whose provider has not yet resolved association.
    pub const fn negotiated(
        lane: EffectExecutionLaneId,
        precision: EffectWorkingPrecision,
        domain: EffectColorDomain,
        formats: crate::ColorFrameAlphaFormats,
    ) -> Self {
        Self {
            lane,
            format: EffectPlannedValueFormat::negotiated(precision, domain, formats),
        }
    }

    /// Owning execution lane.
    pub const fn lane(self) -> EffectExecutionLaneId {
        self.lane
    }

    /// Complete exact-or-negotiated plan representation.
    pub const fn format(self) -> EffectPlannedValueFormat {
        self.format
    }
}

/// Stable plan-local identity of one concrete value materialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EffectMaterializationId(u32);

impl EffectMaterializationId {
    /// Numeric plan-local identity for evidence and tests.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Stable plan-local completion dependency.
///
/// Token zero denotes the externally supplied source value. Every dispatched
/// or transferred materialization receives one unique nonzero token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EffectCompletionToken(u32);

impl EffectCompletionToken {
    /// Numeric plan-local identity for evidence and Adapter submission.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Checked resource limits for one graph-value execution plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectGraphExecutionBudget {
    max_host_bytes: u64,
    max_device_bytes: u64,
    max_transfer_bytes: u64,
    max_materializations: usize,
    max_steps: usize,
}

impl EffectGraphExecutionBudget {
    /// Construct exact frame-local plan limits.
    pub const fn new(
        max_host_bytes: u64,
        max_device_bytes: u64,
        max_transfer_bytes: u64,
        max_materializations: usize,
        max_steps: usize,
    ) -> Self {
        Self {
            max_host_bytes,
            max_device_bytes,
            max_transfer_bytes,
            max_materializations,
            max_steps,
        }
    }

    /// Maximum simultaneously live host bytes.
    pub const fn max_host_bytes(self) -> u64 {
        self.max_host_bytes
    }

    /// Maximum simultaneously live GPU-device bytes.
    pub const fn max_device_bytes(self) -> u64 {
        self.max_device_bytes
    }

    /// Maximum aggregate bytes copied by explicit transfer steps.
    pub const fn max_transfer_bytes(self) -> u64 {
        self.max_transfer_bytes
    }

    /// Maximum concrete materializations, including the source endpoint.
    pub const fn max_materializations(self) -> usize {
        self.max_materializations
    }

    /// Maximum Dispatch, Transfer, and Release steps.
    pub const fn max_steps(self) -> usize {
        self.max_steps
    }
}

/// One exact request for graph-value planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectGraphExecutionRequest {
    frame_extent: EffectFrameExtent,
    input_residency: EffectValueResidency,
    output_residency: EffectValueResidency,
    budget: EffectGraphExecutionBudget,
}

impl EffectGraphExecutionRequest {
    /// Construct one immutable request.
    pub const fn new(
        frame_extent: EffectFrameExtent,
        input_residency: EffectValueResidency,
        output_residency: EffectValueResidency,
        budget: EffectGraphExecutionBudget,
    ) -> Self {
        Self {
            frame_extent,
            input_residency,
            output_residency,
            budget,
        }
    }

    /// Complete frame extent represented by every graph value.
    pub const fn frame_extent(self) -> EffectFrameExtent {
        self.frame_extent
    }

    /// Caller-provided source residency.
    pub const fn input_residency(self) -> EffectValueResidency {
        self.input_residency
    }

    /// Required final output residency.
    pub const fn output_residency(self) -> EffectValueResidency {
        self.output_residency
    }

    /// Frame-local resource limits.
    pub const fn budget(self) -> EffectGraphExecutionBudget {
        self.budget
    }
}

/// One concrete materialization retained by the plan's liveness model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectValueMaterialization {
    id: EffectMaterializationId,
    value: EffectGraphNodeId,
    residency: EffectValueResidency,
    completion: EffectCompletionToken,
    bytes: u64,
}

impl EffectValueMaterialization {
    /// Plan-local identity.
    pub const fn id(self) -> EffectMaterializationId {
        self.id
    }

    /// Semantic value from the unique compiled graph.
    pub const fn value(self) -> EffectGraphNodeId {
        self.value
    }

    /// Concrete lane and representation.
    pub const fn residency(self) -> EffectValueResidency {
        self.residency
    }

    /// Token proving that the producer completed this materialization.
    pub const fn completion(self) -> EffectCompletionToken {
        self.completion
    }

    /// Conservatively retained bytes.
    pub const fn bytes(self) -> u64 {
        self.bytes
    }
}

/// One ordered executable graph-value action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectGraphExecutionStep {
    /// Execute exactly one compiled graph node.
    Dispatch {
        /// Semantic node from the unique compiled graph.
        node: EffectGraphNodeId,
        /// Selected execution lane.
        lane: EffectExecutionLaneId,
        /// Concrete backend owned by that lane.
        backend: EffectProcessingBackend,
        /// Exact working representation.
        precision: EffectWorkingPrecision,
        /// Input materializations in the node's semantic input order.
        inputs: Arc<[EffectMaterializationId]>,
        /// New output materialization.
        output: EffectMaterializationId,
        /// Unique producer-completion dependencies.
        waits: Arc<[EffectCompletionToken]>,
        /// Output completion token.
        signal: EffectCompletionToken,
    },
    /// Copy or convert one graph value through an explicitly declared transfer.
    Transfer {
        /// Semantic graph value retained across the transfer.
        value: EffectGraphNodeId,
        /// Existing source materialization.
        input: EffectMaterializationId,
        /// New destination materialization.
        output: EffectMaterializationId,
        /// Association admission performed once at this concrete seam.
        alpha_admission: EffectAlphaMaterializationAdmission,
        /// Exact source residency.
        from: EffectValueResidency,
        /// Exact destination residency.
        to: EffectValueResidency,
        /// Source producer completion.
        wait: EffectCompletionToken,
        /// Destination completion.
        signal: EffectCompletionToken,
    },
    /// Retire one materialization immediately after its final use.
    Release {
        /// Materialization whose last consumer has completed.
        materialization: EffectMaterializationId,
        /// Completion token of the final consumer. Plan order alone never
        /// authorizes an asynchronous Adapter to free the allocation. The
        /// Adapter must complete this retirement before advancing to the next
        /// plan step so the checked live-set budget remains authoritative.
        after: EffectCompletionToken,
    },
}

/// Immutable graph-value execution plan.
///
/// The plan contains scheduling and resource evidence only. Pixel semantics
/// remain exclusively in the referenced `CompiledEffectGraph`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledEffectValueExecutionPlan {
    graph_fingerprint: [u8; 32],
    frame_extent: EffectFrameExtent,
    input_value: EffectGraphNodeId,
    output_value: EffectGraphNodeId,
    input_materialization: EffectMaterializationId,
    output_materialization: EffectMaterializationId,
    materializations: Arc<[EffectValueMaterialization]>,
    steps: Arc<[EffectGraphExecutionStep]>,
    total_cost: u64,
    peak_host_bytes: u64,
    peak_device_bytes: u64,
    peak_device_materializations: u64,
    transfer_bytes: u64,
}

impl CompiledEffectValueExecutionPlan {
    /// Complete pixel-semantic fingerprint of the compiled graph.
    pub const fn graph_fingerprint(&self) -> [u8; 32] {
        self.graph_fingerprint
    }

    /// Complete frame extent represented by every materialization.
    pub const fn frame_extent(&self) -> EffectFrameExtent {
        self.frame_extent
    }

    /// Unique graph source value.
    pub const fn input_value(&self) -> EffectGraphNodeId {
        self.input_value
    }

    /// Unique graph output value.
    pub const fn output_value(&self) -> EffectGraphNodeId {
        self.output_value
    }

    /// Caller-provided source materialization.
    pub const fn input_materialization(&self) -> EffectMaterializationId {
        self.input_materialization
    }

    /// Materialization satisfying the requested endpoint.
    pub const fn output_materialization(&self) -> EffectMaterializationId {
        self.output_materialization
    }

    /// Every concrete materialization named by the plan.
    pub fn materializations(&self) -> &[EffectValueMaterialization] {
        &self.materializations
    }

    /// Deterministic Dispatch/Transfer/Release sequence.
    pub fn steps(&self) -> &[EffectGraphExecutionStep] {
        &self.steps
    }

    /// Sum of caller-defined dispatch and transfer costs.
    pub const fn total_cost(&self) -> u64 {
        self.total_cost
    }

    /// Checked maximum simultaneously live host bytes.
    pub const fn peak_host_bytes(&self) -> u64 {
        self.peak_host_bytes
    }

    /// Checked maximum simultaneously live GPU-device bytes.
    pub const fn peak_device_bytes(&self) -> u64 {
        self.peak_device_bytes
    }

    /// Exact maximum number of simultaneously live GPU-device values.
    ///
    /// This is measured from the verified liveness set and must be used for
    /// resource-count admission; byte totals cannot conservatively infer it
    /// when U8, F16, and F32 materializations coexist.
    pub const fn peak_device_materializations(&self) -> u64 {
        self.peak_device_materializations
    }

    /// Checked aggregate bytes copied by Transfer steps.
    pub const fn transfer_bytes(&self) -> u64 {
        self.transfer_bytes
    }

    /// Look up one plan-local materialization.
    pub fn materialization(
        &self,
        id: EffectMaterializationId,
    ) -> Option<EffectValueMaterialization> {
        self.materializations.get(id.0 as usize).copied()
    }
}

/// Resource dimension that exceeded its explicit budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectGraphExecutionBudgetKind {
    /// Simultaneously live CPU/external host memory.
    HostBytes,
    /// Simultaneously live GPU-device memory.
    DeviceBytes,
    /// Aggregate transfer traffic.
    TransferBytes,
    /// Number of value materializations.
    Materializations,
    /// Number of executable/lifetime steps.
    Steps,
}

/// Why a graph-value execution plan could not be produced safely.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectGraphExecutionPlanError {
    /// The graph did not contain exactly one reachable source.
    #[error("effect graph requires exactly one reachable source; observed {actual}")]
    InvalidSourceCount {
        /// Reachable source-node count.
        actual: usize,
    },
    /// The compiled graph has no output.
    #[error("effect graph has no output value")]
    MissingOutput,
    /// The compiled graph retained an invalid color-domain crossing.
    #[error("effect graph contains {blockers} blocked color-domain edges")]
    ColorDomainBlocked {
        /// Number of blockers.
        blockers: usize,
    },
    /// No color-domain transfer executor was explicitly supplied.
    #[error("effect graph requires {transitions} color-domain transitions")]
    ColorDomainTransitionsUnsupported {
        /// Number of explicit transitions.
        transitions: usize,
    },
    /// This current-frame planner cannot own continuity state.
    #[error("heterogeneous current-frame execution requires stateless effects")]
    StatefulExecutionUnsupported,
    /// This current-frame planner has no owner for mutable continuity resources.
    #[error("heterogeneous current-frame execution cannot own continuity-session resources")]
    ContinuityResourceUnsupported,
    /// This current-frame planner cannot fetch temporal inputs.
    #[error("heterogeneous current-frame execution requires temporal input {extent:?}")]
    TemporalInputUnsupported {
        /// Required input extent.
        extent: EffectTemporalInputExtent,
    },
    /// An endpoint references an absent lane.
    #[error("effect endpoint references unknown lane {lane:?}")]
    UnknownEndpointLane {
        /// Missing lane.
        lane: EffectExecutionLaneId,
    },
    /// An endpoint requests a representation absent from its lane.
    #[error("effect endpoint lane {lane:?} does not support {precision:?}")]
    UnsupportedEndpointPrecision {
        /// Endpoint lane.
        lane: EffectExecutionLaneId,
        /// Requested representation.
        precision: EffectWorkingPrecision,
    },
    /// The current planner has no concrete executor for the endpoint backend.
    #[error("effect endpoint lane {lane:?} uses unsupported backend {backend:?}")]
    UnsupportedEndpointBackend {
        /// Endpoint lane.
        lane: EffectExecutionLaneId,
        /// Unsupported backend.
        backend: EffectProcessingBackend,
    },
    /// Endpoint domain does not match the unique graph value.
    #[error("effect endpoint for value {value:?} declares {actual:?}, expected {expected:?}")]
    EndpointDomainMismatch {
        /// Source or output graph value.
        value: EffectGraphNodeId,
        /// Compiled value domain.
        expected: EffectColorDomain,
        /// Caller-declared domain.
        actual: EffectColorDomain,
    },
    /// No concrete lane supports one node's exact admitted modes.
    #[error("effect node {node:?} has no executable lane for exact modes {modes:?}")]
    NoExecutionLane {
        /// Unplaceable graph node.
        node: EffectGraphNodeId,
        /// Implementation/Definition mode intersection.
        modes: EffectExecutionModes,
    },
    /// Node-local lanes exist, but its inputs cannot reach any of them.
    #[error("effect node {node:?} cannot receive all graph values through declared transfers")]
    NoValueRoute {
        /// Unreachable graph node.
        node: EffectGraphNodeId,
    },
    /// Final graph output cannot reach the requested endpoint.
    #[error("effect output {value:?} cannot reach its requested residency")]
    NoOutputRoute {
        /// Compiled output value.
        value: EffectGraphNodeId,
    },
    /// Graph, materialization, or token identity exceeded its checked range.
    #[error("effect heterogeneous plan identity overflowed")]
    IdentityOverflow,
    /// Pixel-byte or relative-cost arithmetic overflowed.
    #[error("effect heterogeneous plan arithmetic overflowed")]
    ArithmeticOverflow,
    /// One explicit resource limit was exceeded.
    #[error("effect heterogeneous plan exceeded {kind:?}: required {required}, limit {limit}")]
    BudgetExceeded {
        /// Exhausted resource.
        kind: EffectGraphExecutionBudgetKind,
        /// Checked requirement.
        required: u64,
        /// Configured limit.
        limit: u64,
    },
    /// Internal plan verification found an impossible dependency/lifetime.
    #[error("effect heterogeneous plan verification failed: {reason}")]
    InvalidDerivedPlan {
        /// Stable internal invariant label.
        reason: &'static str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TransferState {
    lane: EffectExecutionLaneId,
    precision: EffectWorkingPrecision,
}

impl TransferState {
    fn from_residency(residency: EffectValueResidency) -> Self {
        Self {
            lane: residency.lane,
            precision: residency.format.precision,
        }
    }
}

#[derive(Debug, Clone)]
struct TransferPath {
    cost: u64,
    transfer_indices: Vec<usize>,
    visited: Vec<TransferState>,
}

#[derive(Debug, Clone)]
struct ExistingValueRoute {
    source: EffectMaterializationId,
    cost: u64,
    transfer_indices: Vec<usize>,
}

#[derive(Debug, Clone)]
struct NodePlacement {
    lane_index: usize,
    precision: EffectWorkingPrecision,
    selection_cost: u64,
}

struct EffectGraphValuePlanner<'a> {
    compiled: &'a CompiledEffectGraph,
    environment: &'a EffectExecutionEnvironment,
    request: EffectGraphExecutionRequest,
    source_value: EffectGraphNodeId,
    output_value: EffectGraphNodeId,
    materializations: Vec<EffectValueMaterialization>,
    by_value: HashMap<EffectGraphNodeId, Vec<EffectMaterializationId>>,
    raw_steps: Vec<EffectGraphExecutionStep>,
    total_cost: u64,
    arithmetic_overflowed: bool,
}

impl<'a> EffectGraphValuePlanner<'a> {
    fn new(
        compiled: &'a CompiledEffectGraph,
        environment: &'a EffectExecutionEnvironment,
        request: EffectGraphExecutionRequest,
    ) -> Result<Self, EffectGraphExecutionPlanError> {
        if compiled.has_raster_growth() {
            return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                reason: "heterogeneous_planner_requires_fixed_rasters",
            });
        }
        validate_current_frame_graph(compiled)?;
        let source_values = compiled
            .schedule()
            .ordered_nodes
            .iter()
            .copied()
            .filter(|node_id| {
                matches!(
                    compiled.graph().node(*node_id).map(|node| &node.kind),
                    Some(EffectGraphNodeKind::Source)
                )
            })
            .collect::<Vec<_>>();
        if source_values.len() != 1 {
            return Err(EffectGraphExecutionPlanError::InvalidSourceCount {
                actual: source_values.len(),
            });
        }
        let source_value = source_values[0];
        let output_value =
            compiled.graph().output.ok_or(EffectGraphExecutionPlanError::MissingOutput)?;
        validate_endpoint(compiled, environment, source_value, request.input_residency)?;
        validate_endpoint(
            compiled,
            environment,
            output_value,
            request.output_residency,
        )?;

        let source_bytes = frame_bytes(
            request.frame_extent,
            request.input_residency.format.precision,
        )?;
        enforce_count_budget(
            1,
            request.budget.max_materializations,
            EffectGraphExecutionBudgetKind::Materializations,
        )?;
        let source = EffectValueMaterialization {
            id: EffectMaterializationId(0),
            value: source_value,
            residency: request.input_residency,
            completion: EffectCompletionToken(0),
            bytes: source_bytes,
        };
        Ok(Self {
            compiled,
            environment,
            request,
            source_value,
            output_value,
            materializations: vec![source],
            by_value: HashMap::from([(source_value, vec![source.id])]),
            raw_steps: Vec::new(),
            total_cost: 0,
            arithmetic_overflowed: false,
        })
    }

    // The executable partition is contiguous in schedule order. A point op
    // before a CPU-only dispatch must stay on CPU too: this executor has no
    // readback step. The general value planner and whole-image GPU pipeline
    // do not share this constraint.
    fn build_cpu_to_gpu(
        self,
    ) -> Result<CompiledEffectValueExecutionPlan, EffectGraphExecutionPlanError> {
        let compiled = self.compiled;
        let cpu_prefix_len = compiled
            .schedule()
            .ordered_nodes
            .iter()
            .rposition(|&id| {
                if !compiled.node_execution_modes(id).is_some_and(|modes| {
                    modes.contains(
                        EffectProcessingBackend::Gpu,
                        EffectWorkingPrecision::Float32,
                    )
                }) {
                    return true;
                }
                // Ordinary spatial passes belong to the image pipeline. The
                // suffix has a separate dispatch for graph-local matte feather.
                match compiled.graph().node(id).map(|node| &node.kind) {
                    Some(EffectGraphNodeKind::DomainEffect { op, domain_contract, .. })
                        if crate::box_blur::MatteFeatherKernel::for_graph_op(
                            op,
                            *domain_contract,
                        )
                        .is_some() =>
                    {
                        false
                    }
                    Some(
                        EffectGraphNodeKind::UnaryEffect { op, .. }
                        | EffectGraphNodeKind::DomainEffect { op, .. },
                    ) => crate::spatial_pass_for(op).is_some(),
                    _ => false,
                }
            })
            .map_or(0, |last| last + 1);
        self.build(cpu_prefix_len)
    }

    fn build(
        mut self,
        cpu_prefix_len: usize,
    ) -> Result<CompiledEffectValueExecutionPlan, EffectGraphExecutionPlanError> {
        let compiled = self.compiled;
        for (index, node_id) in compiled.schedule().ordered_nodes.iter().copied().enumerate() {
            let node = compiled.graph().node(node_id).ok_or(
                EffectGraphExecutionPlanError::InvalidDerivedPlan {
                    reason: "scheduled_node_missing",
                },
            )?;
            if matches!(&node.kind, EffectGraphNodeKind::Source) {
                continue;
            }
            let input_values = node.input_ids();
            let allowed = if index < cpu_prefix_len {
                EffectExecutionModes::CPU_F32
            } else {
                EffectExecutionModes::ALL
            };
            let placement = self.choose_node_placement(node_id, &input_values, allowed)?;
            let lane = self.environment.lanes()[placement.lane_index];
            let mut routed_by_value = HashMap::new();
            let mut routed_values = HashSet::new();
            for value in input_values.iter().copied() {
                if !routed_values.insert(value) {
                    continue;
                }
                let domain = self.value_domain(value)?;
                let residency = self.value_residency(value, lane, placement.precision, domain)?;
                let materialization =
                    self.ensure_materialization(value, residency).map_err(|error| match error {
                        EffectGraphExecutionPlanError::NoOutputRoute { .. } => {
                            EffectGraphExecutionPlanError::NoValueRoute { node: node_id }
                        }
                        other => other,
                    })?;
                routed_by_value.insert(value, materialization);
            }
            let inputs =
                input_values.iter().map(|value| routed_by_value[value]).collect::<Vec<_>>();
            let waits = unique_waits(&inputs, &self.materializations)?;
            let output_domain = self.value_domain(node_id)?;
            let output_residency =
                self.value_residency(node_id, lane, placement.precision, output_domain)?;
            let output = self.allocate_materialization(node_id, output_residency)?;
            let signal = self.materialization(output)?.completion;
            self.push_raw_step(EffectGraphExecutionStep::Dispatch {
                node: node_id,
                lane: lane.id(),
                backend: lane.backend(),
                precision: placement.precision,
                inputs: inputs.into(),
                output,
                waits: waits.into(),
                signal,
            })?;
            self.by_value.entry(node_id).or_default().push(output);
            self.total_cost = self
                .total_cost
                .checked_add(u64::from(lane.dispatch_cost()))
                .ok_or(EffectGraphExecutionPlanError::ArithmeticOverflow)?;
        }

        let output_materialization = self
            .ensure_materialization(self.output_value, self.request.output_residency)
            .map_err(|error| match error {
                EffectGraphExecutionPlanError::NoOutputRoute { .. } => {
                    EffectGraphExecutionPlanError::NoOutputRoute { value: self.output_value }
                }
                other => other,
            })?;
        let steps = insert_last_use_releases(
            &self.raw_steps,
            &self.materializations,
            output_materialization,
        )?;
        enforce_count_budget(
            self.materializations.len(),
            self.request.budget.max_materializations,
            EffectGraphExecutionBudgetKind::Materializations,
        )?;
        enforce_count_budget(
            steps.len(),
            self.request.budget.max_steps,
            EffectGraphExecutionBudgetKind::Steps,
        )?;
        if self.arithmetic_overflowed {
            return Err(EffectGraphExecutionPlanError::ArithmeticOverflow);
        }
        let usage = verify_and_measure_plan(
            self.compiled,
            self.environment,
            &self.materializations,
            &steps,
            EffectMaterializationId(0),
            output_materialization,
            self.request.budget,
        )?;
        Ok(CompiledEffectValueExecutionPlan {
            graph_fingerprint: self.compiled.semantic_fingerprint(),
            frame_extent: self.request.frame_extent,
            input_value: self.source_value,
            output_value: self.output_value,
            input_materialization: EffectMaterializationId(0),
            output_materialization,
            materializations: self.materializations.into(),
            steps: steps.into(),
            total_cost: self.total_cost,
            peak_host_bytes: usage.peak_host_bytes,
            peak_device_bytes: usage.peak_device_bytes,
            peak_device_materializations: usage.peak_device_materializations,
            transfer_bytes: usage.transfer_bytes,
        })
    }

    fn value_residency(
        &self,
        value: EffectGraphNodeId,
        lane: EffectExecutionLane,
        precision: EffectWorkingPrecision,
        domain: EffectColorDomain,
    ) -> Result<EffectValueResidency, EffectGraphExecutionPlanError> {
        if lane.backend() == EffectProcessingBackend::Gpu {
            return Ok(EffectValueResidency::new(
                lane.id(),
                EffectValueFormat::new(
                    precision,
                    domain,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
            ));
        }
        if value == self.source_value {
            let source = self.request.input_residency.format;
            return Ok(EffectValueResidency {
                lane: lane.id(),
                format: EffectPlannedValueFormat { precision, domain, alpha: source.alpha },
            });
        }
        let contract = self.compiled.node_alpha_contract(value).ok_or(
            EffectGraphExecutionPlanError::InvalidDerivedPlan {
                reason: "compiled_alpha_contract_missing",
            },
        )?;
        let alpha = match contract.output() {
            crate::EffectAlphaOutputContract::Fixed(alpha) => EffectPlannedAlpha::Exact(alpha),
            crate::EffectAlphaOutputContract::Negotiated(formats) => {
                EffectPlannedAlpha::Negotiated(formats)
            }
            crate::EffectAlphaOutputContract::Preserve => {
                EffectPlannedAlpha::Negotiated(contract.inputs())
            }
        };
        Ok(EffectValueResidency {
            lane: lane.id(),
            format: EffectPlannedValueFormat { precision, domain, alpha },
        })
    }

    fn choose_node_placement(
        &mut self,
        node_id: EffectGraphNodeId,
        input_values: &[EffectGraphNodeId],
        allowed: EffectExecutionModes,
    ) -> Result<NodePlacement, EffectGraphExecutionPlanError> {
        let modes = self
            .compiled
            .node_execution_modes(node_id)
            .unwrap_or(EffectExecutionModes::NONE)
            .intersection(allowed);
        let mut has_lane = false;
        let mut best = None::<NodePlacement>;
        let environment = self.environment;
        for (lane_index, lane) in environment.lanes().iter().copied().enumerate() {
            if !supported_planner_backend(lane.backend()) {
                continue;
            }
            for precision in ordered_precisions() {
                if !lane.supported_precisions().contains(precision)
                    || !modes.contains(lane.backend(), precision)
                {
                    continue;
                }
                has_lane = true;
                let mut cost = u64::from(lane.dispatch_cost());
                let mut reachable = true;
                let mut seen_values = HashSet::new();
                for value in input_values.iter().copied() {
                    if !seen_values.insert(value) {
                        continue;
                    }
                    let domain = self.value_domain(value)?;
                    let target = self.value_residency(value, lane, precision, domain)?;
                    let Some(route) = self.route_existing_value(value, target) else {
                        reachable = false;
                        break;
                    };
                    let Some(next) = cost.checked_add(route.cost) else {
                        self.arithmetic_overflowed = true;
                        reachable = false;
                        break;
                    };
                    cost = next;
                }
                if !reachable {
                    continue;
                }
                if node_id == self.output_value {
                    let output_domain = self.value_domain(node_id)?;
                    let produced = self.value_residency(node_id, lane, precision, output_domain)?;
                    let Some(path) =
                        transfer_path(self.environment, produced, self.request.output_residency)
                    else {
                        continue;
                    };
                    let Some(next) = cost.checked_add(path.cost) else {
                        self.arithmetic_overflowed = true;
                        continue;
                    };
                    cost = next;
                }
                let candidate = NodePlacement { lane_index, precision, selection_cost: cost };
                if best
                    .as_ref()
                    .is_none_or(|current| candidate.selection_cost < current.selection_cost)
                {
                    best = Some(candidate);
                }
            }
        }
        best.ok_or({
            if !has_lane {
                EffectGraphExecutionPlanError::NoExecutionLane { node: node_id, modes }
            } else if self.arithmetic_overflowed {
                EffectGraphExecutionPlanError::ArithmeticOverflow
            } else {
                EffectGraphExecutionPlanError::NoValueRoute { node: node_id }
            }
        })
    }

    fn ensure_materialization(
        &mut self,
        value: EffectGraphNodeId,
        target: EffectValueResidency,
    ) -> Result<EffectMaterializationId, EffectGraphExecutionPlanError> {
        let route = self
            .route_existing_value(value, target)
            .ok_or(EffectGraphExecutionPlanError::NoOutputRoute { value })?;
        let mut current = route.source;
        for transfer_index in route.transfer_indices {
            let transfer = self.environment.transfers()[transfer_index];
            let source = self.materialization(current)?;
            let to_lane = lane_by_id(self.environment, transfer.to_lane()).ok_or(
                EffectGraphExecutionPlanError::InvalidDerivedPlan {
                    reason: "transfer_destination_lane_missing",
                },
            )?;
            let (alpha, alpha_admission) = if to_lane.backend() == EffectProcessingBackend::Gpu {
                let alpha =
                    EffectPlannedAlpha::Exact(mondrian_core::ColorFrameAlpha::StraightCoverage);
                let admission = if source.residency.format.alpha == alpha {
                    EffectAlphaMaterializationAdmission::Preserve
                } else {
                    EffectAlphaMaterializationAdmission::FiniteStraightCoverage
                };
                (alpha, admission)
            } else {
                (
                    source.residency.format.alpha,
                    EffectAlphaMaterializationAdmission::Preserve,
                )
            };
            let next_residency = EffectValueResidency {
                lane: transfer.to_lane(),
                format: EffectPlannedValueFormat {
                    precision: transfer.to_precision(),
                    domain: source.residency.format.domain,
                    alpha,
                },
            };
            if let Some(existing) = self.exact_materialization(value, next_residency) {
                current = existing;
                continue;
            }
            let output = self.allocate_materialization(value, next_residency)?;
            let destination = self.materialization(output)?;
            self.push_raw_step(EffectGraphExecutionStep::Transfer {
                value,
                input: current,
                output,
                alpha_admission,
                from: source.residency,
                to: destination.residency,
                wait: source.completion,
                signal: destination.completion,
            })?;
            self.by_value.entry(value).or_default().push(output);
            self.total_cost = self
                .total_cost
                .checked_add(u64::from(transfer.cost()))
                .ok_or(EffectGraphExecutionPlanError::ArithmeticOverflow)?;
            current = output;
        }
        let resolved = self.materialization(current)?.residency;
        if resolved.lane != target.lane || !target.format.admits_planned(resolved.format) {
            return Err(EffectGraphExecutionPlanError::NoOutputRoute { value });
        }
        Ok(current)
    }

    fn route_existing_value(
        &self,
        value: EffectGraphNodeId,
        target: EffectValueResidency,
    ) -> Option<ExistingValueRoute> {
        let mut best = None::<ExistingValueRoute>;
        for source in self.by_value.get(&value)?.iter().copied() {
            let materialization = self.materializations.get(source.0 as usize)?;
            let Some(path) = transfer_path(self.environment, materialization.residency, target)
            else {
                continue;
            };
            let candidate = ExistingValueRoute {
                source,
                cost: path.cost,
                transfer_indices: path.transfer_indices,
            };
            if best.as_ref().is_none_or(|current| {
                (
                    candidate.cost,
                    candidate.source,
                    candidate.transfer_indices.as_slice(),
                ) < (
                    current.cost,
                    current.source,
                    current.transfer_indices.as_slice(),
                )
            }) {
                best = Some(candidate);
            }
        }
        best
    }

    fn exact_materialization(
        &self,
        value: EffectGraphNodeId,
        residency: EffectValueResidency,
    ) -> Option<EffectMaterializationId> {
        self.by_value.get(&value)?.iter().copied().find(|id| {
            self.materializations.get(id.0 as usize).is_some_and(|materialization| {
                materialization.residency.lane == residency.lane
                    && residency.format.admits_planned(materialization.residency.format)
            })
        })
    }

    fn allocate_materialization(
        &mut self,
        value: EffectGraphNodeId,
        residency: EffectValueResidency,
    ) -> Result<EffectMaterializationId, EffectGraphExecutionPlanError> {
        let required = self
            .materializations
            .len()
            .checked_add(1)
            .ok_or(EffectGraphExecutionPlanError::ArithmeticOverflow)?;
        enforce_count_budget(
            required,
            self.request.budget.max_materializations,
            EffectGraphExecutionBudgetKind::Materializations,
        )?;
        let index = u32::try_from(self.materializations.len())
            .map_err(|_| EffectGraphExecutionPlanError::IdentityOverflow)?;
        let completion = index;
        let bytes = frame_bytes(self.request.frame_extent, residency.format.precision)?;
        let id = EffectMaterializationId(index);
        self.materializations.push(EffectValueMaterialization {
            id,
            value,
            residency,
            completion: EffectCompletionToken(completion),
            bytes,
        });
        Ok(id)
    }

    fn push_raw_step(
        &mut self,
        step: EffectGraphExecutionStep,
    ) -> Result<(), EffectGraphExecutionPlanError> {
        let required = self
            .raw_steps
            .len()
            .checked_add(1)
            .ok_or(EffectGraphExecutionPlanError::ArithmeticOverflow)?;
        enforce_count_budget(
            required,
            self.request.budget.max_steps,
            EffectGraphExecutionBudgetKind::Steps,
        )?;
        self.raw_steps.push(step);
        Ok(())
    }

    fn materialization(
        &self,
        id: EffectMaterializationId,
    ) -> Result<EffectValueMaterialization, EffectGraphExecutionPlanError> {
        self.materializations.get(id.0 as usize).copied().ok_or(
            EffectGraphExecutionPlanError::InvalidDerivedPlan { reason: "materialization_missing" },
        )
    }

    fn value_domain(
        &self,
        value: EffectGraphNodeId,
    ) -> Result<EffectColorDomain, EffectGraphExecutionPlanError> {
        self.compiled.domain_plan().node_output_domains.get(&value).copied().ok_or(
            EffectGraphExecutionPlanError::InvalidDerivedPlan { reason: "value_domain_missing" },
        )
    }
}

/// Derive one deterministic graph-value-aware execution plan.
pub fn plan_effect_graph_value_execution(
    compiled: &CompiledEffectGraph,
    environment: &EffectExecutionEnvironment,
    request: EffectGraphExecutionRequest,
) -> Result<CompiledEffectValueExecutionPlan, EffectGraphExecutionPlanError> {
    EffectGraphValuePlanner::new(compiled, environment, request)?.build(0)
}

impl CompiledEffectGraph {
    /// Derive one deterministic graph-value-aware execution plan.
    pub fn plan_heterogeneous_execution(
        &self,
        environment: &EffectExecutionEnvironment,
        request: EffectGraphExecutionRequest,
    ) -> Result<CompiledEffectValueExecutionPlan, EffectGraphExecutionPlanError> {
        plan_effect_graph_value_execution(self, environment, request)
    }
}

fn validate_current_frame_graph(
    compiled: &CompiledEffectGraph,
) -> Result<(), EffectGraphExecutionPlanError> {
    if !compiled.domain_plan().blockers.is_empty() {
        return Err(EffectGraphExecutionPlanError::ColorDomainBlocked {
            blockers: compiled.domain_plan().blockers.len(),
        });
    }
    if !compiled.domain_plan().transitions.is_empty() {
        return Err(
            EffectGraphExecutionPlanError::ColorDomainTransitionsUnsupported {
                transitions: compiled.domain_plan().transitions.len(),
            },
        );
    }
    let aggregate = compiled.execution_envelope().aggregate();
    if aggregate.state_model != EffectStateModel::Stateless {
        return Err(EffectGraphExecutionPlanError::StatefulExecutionUnsupported);
    }
    if aggregate.resource_lifetime == EffectResourceLifetime::ContinuitySession {
        return Err(EffectGraphExecutionPlanError::ContinuityResourceUnsupported);
    }
    if aggregate.temporal_input != EffectTemporalInputExtent::CURRENT_FRAME {
        return Err(EffectGraphExecutionPlanError::TemporalInputUnsupported {
            extent: aggregate.temporal_input,
        });
    }
    Ok(())
}

fn validate_endpoint(
    compiled: &CompiledEffectGraph,
    environment: &EffectExecutionEnvironment,
    value: EffectGraphNodeId,
    residency: EffectValueResidency,
) -> Result<(), EffectGraphExecutionPlanError> {
    let lane = lane_by_id(environment, residency.lane)
        .ok_or(EffectGraphExecutionPlanError::UnknownEndpointLane { lane: residency.lane })?;
    if !lane.supported_precisions().contains(residency.format.precision) {
        return Err(
            EffectGraphExecutionPlanError::UnsupportedEndpointPrecision {
                lane: residency.lane,
                precision: residency.format.precision,
            },
        );
    }
    if !supported_planner_backend(lane.backend()) {
        return Err(EffectGraphExecutionPlanError::UnsupportedEndpointBackend {
            lane: residency.lane,
            backend: lane.backend(),
        });
    }
    let expected = compiled.domain_plan().node_output_domains.get(&value).copied().ok_or(
        EffectGraphExecutionPlanError::InvalidDerivedPlan { reason: "endpoint_domain_missing" },
    )?;
    if expected != residency.format.domain {
        return Err(EffectGraphExecutionPlanError::EndpointDomainMismatch {
            value,
            expected,
            actual: residency.format.domain,
        });
    }
    Ok(())
}

fn supported_planner_backend(backend: EffectProcessingBackend) -> bool {
    matches!(
        backend,
        EffectProcessingBackend::Cpu | EffectProcessingBackend::Gpu
    )
}

fn lane_by_id(
    environment: &EffectExecutionEnvironment,
    lane_id: EffectExecutionLaneId,
) -> Option<EffectExecutionLane> {
    environment.lanes().iter().copied().find(|lane| lane.id() == lane_id)
}

fn ordered_precisions() -> [EffectWorkingPrecision; 3] {
    [
        EffectWorkingPrecision::NormalizedU8,
        EffectWorkingPrecision::Float16,
        EffectWorkingPrecision::Float32,
    ]
}

fn valid_alpha_transfer(
    admission: EffectAlphaMaterializationAdmission,
    from: EffectValueResidency,
    to: EffectValueResidency,
) -> bool {
    match admission {
        // Preserve concerns association, not physical sample precision. The
        // directed environment transfer and full step validator separately
        // authorize the exact precision pair, domain, value and completion.
        EffectAlphaMaterializationAdmission::Preserve => {
            from.format.alpha.formats().is_subset_of(to.format.alpha.formats())
        }
        EffectAlphaMaterializationAdmission::FiniteStraightCoverage => {
            to.format.alpha
                == EffectPlannedAlpha::Exact(mondrian_core::ColorFrameAlpha::StraightCoverage)
        }
    }
}

fn transfer_path(
    environment: &EffectExecutionEnvironment,
    from: EffectValueResidency,
    to: EffectValueResidency,
) -> Option<TransferPath> {
    if from.format.domain != to.format.domain {
        return None;
    }
    let from_state = TransferState::from_residency(from);
    let to_state = TransferState::from_residency(to);
    if from_state == to_state && !to.format.admits_planned(from.format) {
        return None;
    }
    if from_state == to_state {
        return Some(TransferPath {
            cost: 0,
            transfer_indices: Vec::new(),
            visited: vec![from_state],
        });
    }
    let mut states = Vec::new();
    for lane in environment.lanes().iter().copied() {
        for precision in ordered_precisions() {
            if lane.supported_precisions().contains(precision) {
                states.push(TransferState { lane: lane.id(), precision });
            }
        }
    }
    let from_index = states.iter().position(|state| *state == from_state)?;
    let to_index = states.iter().position(|state| *state == to_state)?;
    let mut best = vec![None::<TransferPath>; states.len()];
    best[from_index] = Some(TransferPath {
        cost: 0,
        transfer_indices: Vec::new(),
        visited: vec![from_state],
    });
    for _ in 0..states.len() {
        let previous = best.clone();
        let mut changed = false;
        for (transfer_index, transfer) in environment.transfers().iter().copied().enumerate() {
            let transfer_from = TransferState {
                lane: transfer.from_lane(),
                precision: transfer.from_precision(),
            };
            let transfer_to = TransferState {
                lane: transfer.to_lane(),
                precision: transfer.to_precision(),
            };
            let Some(source_index) = states.iter().position(|state| *state == transfer_from) else {
                continue;
            };
            let Some(destination_index) = states.iter().position(|state| *state == transfer_to)
            else {
                continue;
            };
            let Some(path) = previous[source_index].as_ref() else {
                continue;
            };
            if path.visited.contains(&transfer_to) {
                continue;
            }
            let Some(cost) = path.cost.checked_add(u64::from(transfer.cost())) else {
                continue;
            };
            let mut candidate = path.clone();
            candidate.cost = cost;
            candidate.transfer_indices.push(transfer_index);
            candidate.visited.push(transfer_to);
            if best[destination_index].as_ref().is_none_or(|current| {
                (candidate.cost, candidate.transfer_indices.as_slice())
                    < (current.cost, current.transfer_indices.as_slice())
            }) {
                best[destination_index] = Some(candidate);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    best[to_index].clone()
}

fn frame_bytes(
    extent: EffectFrameExtent,
    precision: EffectWorkingPrecision,
) -> Result<u64, EffectGraphExecutionPlanError> {
    let bytes_per_pixel = match precision {
        EffectWorkingPrecision::NormalizedU8 => 4_u64,
        EffectWorkingPrecision::Float16 => 8_u64,
        EffectWorkingPrecision::Float32 => 16_u64,
    };
    u64::from(extent.width())
        .checked_mul(u64::from(extent.height()))
        .and_then(|pixels| pixels.checked_mul(bytes_per_pixel))
        .ok_or(EffectGraphExecutionPlanError::ArithmeticOverflow)
}

fn unique_waits(
    inputs: &[EffectMaterializationId],
    materializations: &[EffectValueMaterialization],
) -> Result<Vec<EffectCompletionToken>, EffectGraphExecutionPlanError> {
    let mut waits = Vec::new();
    for input in inputs {
        let completion = materializations
            .get(input.0 as usize)
            .map(|materialization| materialization.completion)
            .ok_or(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                reason: "dispatch_input_missing",
            })?;
        if !waits.contains(&completion) {
            waits.push(completion);
        }
    }
    Ok(waits)
}

fn step_inputs(step: &EffectGraphExecutionStep) -> &[EffectMaterializationId] {
    match step {
        EffectGraphExecutionStep::Dispatch { inputs, .. } => inputs,
        EffectGraphExecutionStep::Transfer { input, .. } => std::slice::from_ref(input),
        EffectGraphExecutionStep::Release { .. } => &[],
    }
}

fn step_signal(step: &EffectGraphExecutionStep) -> Option<EffectCompletionToken> {
    match step {
        EffectGraphExecutionStep::Dispatch { signal, .. }
        | EffectGraphExecutionStep::Transfer { signal, .. } => Some(*signal),
        EffectGraphExecutionStep::Release { .. } => None,
    }
}

fn insert_last_use_releases(
    raw_steps: &[EffectGraphExecutionStep],
    materializations: &[EffectValueMaterialization],
    output: EffectMaterializationId,
) -> Result<Vec<EffectGraphExecutionStep>, EffectGraphExecutionPlanError> {
    let mut last_use = vec![None::<usize>; materializations.len()];
    for (step_index, step) in raw_steps.iter().enumerate() {
        for input in step_inputs(step) {
            let slot = last_use.get_mut(input.0 as usize).ok_or(
                EffectGraphExecutionPlanError::InvalidDerivedPlan {
                    reason: "last_use_input_missing",
                },
            )?;
            *slot = Some(step_index);
        }
    }
    let mut releases = vec![Vec::<EffectMaterializationId>::new(); raw_steps.len()];
    for materialization in materializations {
        if materialization.id == output {
            continue;
        }
        let Some(step_index) = last_use[materialization.id.0 as usize] else {
            return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                reason: "non_output_materialization_has_no_consumer",
            });
        };
        releases[step_index].push(materialization.id);
    }
    let mut steps = Vec::with_capacity(
        raw_steps
            .len()
            .checked_add(materializations.len().saturating_sub(1))
            .ok_or(EffectGraphExecutionPlanError::ArithmeticOverflow)?,
    );
    for (step_index, step) in raw_steps.iter().enumerate() {
        steps.push(step.clone());
        let after = step_signal(step).ok_or(EffectGraphExecutionPlanError::InvalidDerivedPlan {
            reason: "raw_step_has_no_completion_signal",
        })?;
        releases[step_index].sort_unstable();
        for materialization in releases[step_index].iter().copied() {
            steps.push(EffectGraphExecutionStep::Release { materialization, after });
        }
    }
    Ok(steps)
}

#[derive(Debug, Clone, Copy)]
struct PlanResourceUsage {
    peak_host_bytes: u64,
    peak_device_bytes: u64,
    peak_device_materializations: u64,
    transfer_bytes: u64,
}

fn verify_and_measure_plan(
    compiled: &CompiledEffectGraph,
    environment: &EffectExecutionEnvironment,
    materializations: &[EffectValueMaterialization],
    steps: &[EffectGraphExecutionStep],
    input: EffectMaterializationId,
    output: EffectMaterializationId,
    budget: EffectGraphExecutionBudget,
) -> Result<PlanResourceUsage, EffectGraphExecutionPlanError> {
    for (index, materialization) in materializations.iter().copied().enumerate() {
        if materialization.id.0 as usize != index
            || materialization.completion.0 != materialization.id.0
            || compiled.graph().node(materialization.value).is_none()
        {
            return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                reason: "materialization_identity_or_value_invalid",
            });
        }
    }
    let mut live = HashSet::<EffectMaterializationId>::new();
    let mut host_bytes = 0_u64;
    let mut device_bytes = 0_u64;
    let mut peak_host_bytes = 0_u64;
    let mut peak_device_bytes = 0_u64;
    let mut device_materializations = 0_u64;
    let mut peak_device_materializations = 0_u64;
    let mut transfer_bytes = 0_u64;
    let mut last_submitted_signal = None;
    let mut last_submitted_inputs = Vec::new();
    let source = materializations.get(input.0 as usize).ok_or(
        EffectGraphExecutionPlanError::InvalidDerivedPlan {
            reason: "source_materialization_missing",
        },
    )?;
    if source.value
        != compiled
            .schedule()
            .ordered_nodes
            .iter()
            .copied()
            .find(|node_id| {
                matches!(
                    compiled.graph().node(*node_id).map(|node| &node.kind),
                    Some(EffectGraphNodeKind::Source)
                )
            })
            .ok_or(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                reason: "source_value_missing_during_verification",
            })?
    {
        return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
            reason: "source_materialization_value_mismatch",
        });
    }
    add_live_bytes(environment, *source, &mut host_bytes, &mut device_bytes)?;
    if materialization_uses_device(environment, *source)? {
        device_materializations = 1;
    }
    live.insert(input);
    peak_host_bytes = peak_host_bytes.max(host_bytes);
    peak_device_bytes = peak_device_bytes.max(device_bytes);
    peak_device_materializations = peak_device_materializations.max(device_materializations);

    for step in steps {
        match step {
            EffectGraphExecutionStep::Dispatch {
                node,
                lane,
                backend,
                precision,
                inputs,
                output: step_output,
                waits,
                signal,
                ..
            } => {
                for input in inputs.iter() {
                    if !live.contains(input) {
                        return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                            reason: "dispatch_use_before_ready_or_after_release",
                        });
                    }
                }
                let expected_waits = unique_waits(inputs, materializations)?;
                if expected_waits.as_slice() != waits.as_ref() {
                    return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                        reason: "dispatch_wait_set_mismatch",
                    });
                }
                let produced = materializations.get(step_output.0 as usize).ok_or(
                    EffectGraphExecutionPlanError::InvalidDerivedPlan {
                        reason: "dispatch_output_missing",
                    },
                )?;
                let graph_node = compiled.graph().node(*node).ok_or(
                    EffectGraphExecutionPlanError::InvalidDerivedPlan {
                        reason: "dispatch_node_missing",
                    },
                )?;
                let expected_inputs = graph_node.input_ids();
                let input_values = inputs
                    .iter()
                    .map(|input| {
                        materializations
                            .get(input.0 as usize)
                            .map(|materialization| materialization.value)
                            .ok_or(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                                reason: "dispatch_input_materialization_missing",
                            })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let lane_contract = lane_by_id(environment, *lane).ok_or(
                    EffectGraphExecutionPlanError::InvalidDerivedPlan {
                        reason: "dispatch_lane_missing",
                    },
                )?;
                let expected_domain =
                    compiled.domain_plan().node_output_domains.get(node).copied().ok_or(
                        EffectGraphExecutionPlanError::InvalidDerivedPlan {
                            reason: "dispatch_output_domain_missing",
                        },
                    )?;
                if expected_inputs != input_values
                    || produced.value != *node
                    || produced.residency.lane != *lane
                    || produced.residency.format.precision != *precision
                    || produced.residency.format.domain != expected_domain
                    || lane_contract.backend() != *backend
                    || !lane_contract.supported_precisions().contains(*precision)
                    || !compiled
                        .node_execution_modes(*node)
                        .is_some_and(|modes| modes.contains(*backend, *precision))
                    || produced.completion != *signal
                    || !live.insert(*step_output)
                {
                    return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                        reason: "dispatch_contract_or_output_invalid",
                    });
                }
                add_live_bytes(environment, *produced, &mut host_bytes, &mut device_bytes)?;
                if materialization_uses_device(environment, *produced)? {
                    device_materializations = device_materializations
                        .checked_add(1)
                        .ok_or(EffectGraphExecutionPlanError::ArithmeticOverflow)?;
                }
                last_submitted_signal = Some(*signal);
                last_submitted_inputs.clear();
                last_submitted_inputs.extend_from_slice(inputs);
            }
            EffectGraphExecutionStep::Transfer {
                value,
                input: step_input,
                output: step_output,
                alpha_admission,
                from,
                to,
                wait,
                signal,
            } => {
                if !live.contains(step_input) {
                    return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                        reason: "transfer_use_before_ready_or_after_release",
                    });
                }
                let source = materializations.get(step_input.0 as usize).ok_or(
                    EffectGraphExecutionPlanError::InvalidDerivedPlan {
                        reason: "transfer_input_missing",
                    },
                )?;
                let destination = materializations.get(step_output.0 as usize).ok_or(
                    EffectGraphExecutionPlanError::InvalidDerivedPlan {
                        reason: "transfer_output_missing",
                    },
                )?;
                if source.value != *value
                    || destination.value != *value
                    || source.residency != *from
                    || destination.residency != *to
                    || from.format.domain != to.format.domain
                    || !valid_alpha_transfer(*alpha_admission, *from, *to)
                    || !environment.transfers().iter().any(|transfer| {
                        transfer.from_lane() == from.lane
                            && transfer.from_precision() == from.format.precision
                            && transfer.to_lane() == to.lane
                            && transfer.to_precision() == to.format.precision
                    })
                    || source.completion != *wait
                    || destination.completion != *signal
                    || !live.insert(*step_output)
                {
                    return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                        reason: "transfer_contract_mismatch",
                    });
                }
                transfer_bytes = transfer_bytes
                    .checked_add(destination.bytes)
                    .ok_or(EffectGraphExecutionPlanError::ArithmeticOverflow)?;
                add_live_bytes(
                    environment,
                    *destination,
                    &mut host_bytes,
                    &mut device_bytes,
                )?;
                if materialization_uses_device(environment, *destination)? {
                    device_materializations = device_materializations
                        .checked_add(1)
                        .ok_or(EffectGraphExecutionPlanError::ArithmeticOverflow)?;
                }
                last_submitted_signal = Some(*signal);
                last_submitted_inputs.clear();
                last_submitted_inputs.push(*step_input);
            }
            EffectGraphExecutionStep::Release { materialization, after } => {
                if Some(*after) != last_submitted_signal
                    || !last_submitted_inputs.contains(materialization)
                    || *materialization == output
                    || !live.remove(materialization)
                {
                    return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
                        reason: "invalid_duplicate_or_unordered_release",
                    });
                }
                let released = materializations.get(materialization.0 as usize).ok_or(
                    EffectGraphExecutionPlanError::InvalidDerivedPlan {
                        reason: "release_materialization_missing",
                    },
                )?;
                remove_live_bytes(environment, *released, &mut host_bytes, &mut device_bytes)?;
                if materialization_uses_device(environment, *released)? {
                    device_materializations = device_materializations.checked_sub(1).ok_or(
                        EffectGraphExecutionPlanError::InvalidDerivedPlan {
                            reason: "live_device_materialization_accounting_underflow",
                        },
                    )?;
                }
            }
        }
        peak_host_bytes = peak_host_bytes.max(host_bytes);
        peak_device_bytes = peak_device_bytes.max(device_bytes);
        peak_device_materializations = peak_device_materializations.max(device_materializations);
    }
    if live != HashSet::from([output]) {
        return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
            reason: "terminal_live_set_is_not_exact_output",
        });
    }
    let final_output = materializations.get(output.0 as usize).ok_or(
        EffectGraphExecutionPlanError::InvalidDerivedPlan {
            reason: "terminal_output_materialization_missing",
        },
    )?;
    if compiled.graph().output != Some(final_output.value) {
        return Err(EffectGraphExecutionPlanError::InvalidDerivedPlan {
            reason: "terminal_output_value_mismatch",
        });
    }
    enforce_byte_budget(
        peak_host_bytes,
        budget.max_host_bytes,
        EffectGraphExecutionBudgetKind::HostBytes,
    )?;
    enforce_byte_budget(
        peak_device_bytes,
        budget.max_device_bytes,
        EffectGraphExecutionBudgetKind::DeviceBytes,
    )?;
    enforce_byte_budget(
        transfer_bytes,
        budget.max_transfer_bytes,
        EffectGraphExecutionBudgetKind::TransferBytes,
    )?;
    Ok(PlanResourceUsage {
        peak_host_bytes,
        peak_device_bytes,
        peak_device_materializations,
        transfer_bytes,
    })
}

fn materialization_uses_device(
    environment: &EffectExecutionEnvironment,
    materialization: EffectValueMaterialization,
) -> Result<bool, EffectGraphExecutionPlanError> {
    let lane = lane_by_id(environment, materialization.residency.lane).ok_or(
        EffectGraphExecutionPlanError::InvalidDerivedPlan {
            reason: "live_materialization_lane_missing",
        },
    )?;
    Ok(lane.backend() == EffectProcessingBackend::Gpu)
}

fn add_live_bytes(
    environment: &EffectExecutionEnvironment,
    materialization: EffectValueMaterialization,
    host_bytes: &mut u64,
    device_bytes: &mut u64,
) -> Result<(), EffectGraphExecutionPlanError> {
    let lane = lane_by_id(environment, materialization.residency.lane).ok_or(
        EffectGraphExecutionPlanError::InvalidDerivedPlan {
            reason: "live_materialization_lane_missing",
        },
    )?;
    let target = if lane.backend() == EffectProcessingBackend::Gpu {
        device_bytes
    } else {
        host_bytes
    };
    *target = target
        .checked_add(materialization.bytes)
        .ok_or(EffectGraphExecutionPlanError::ArithmeticOverflow)?;
    Ok(())
}

fn remove_live_bytes(
    environment: &EffectExecutionEnvironment,
    materialization: EffectValueMaterialization,
    host_bytes: &mut u64,
    device_bytes: &mut u64,
) -> Result<(), EffectGraphExecutionPlanError> {
    let lane = lane_by_id(environment, materialization.residency.lane).ok_or(
        EffectGraphExecutionPlanError::InvalidDerivedPlan {
            reason: "released_materialization_lane_missing",
        },
    )?;
    let target = if lane.backend() == EffectProcessingBackend::Gpu {
        device_bytes
    } else {
        host_bytes
    };
    *target = target.checked_sub(materialization.bytes).ok_or(
        EffectGraphExecutionPlanError::InvalidDerivedPlan {
            reason: "live_byte_accounting_underflow",
        },
    )?;
    Ok(())
}

fn enforce_count_budget(
    required: usize,
    limit: usize,
    kind: EffectGraphExecutionBudgetKind,
) -> Result<(), EffectGraphExecutionPlanError> {
    if required > limit {
        return Err(EffectGraphExecutionPlanError::BudgetExceeded {
            kind,
            required: u64::try_from(required).unwrap_or(u64::MAX),
            limit: u64::try_from(limit).unwrap_or(u64::MAX),
        });
    }
    Ok(())
}

fn enforce_byte_budget(
    required: u64,
    limit: u64,
    kind: EffectGraphExecutionBudgetKind,
) -> Result<(), EffectGraphExecutionPlanError> {
    if required > limit {
        return Err(EffectGraphExecutionPlanError::BudgetExceeded { kind, required, limit });
    }
    Ok(())
}

/// Exact CPU completion and pending GPU handoff facts for one frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeterogeneousCpuCompletionEvidence {
    graph_fingerprint: [u8; 32],
    generation: u64,
    frame_extent: EffectFrameExtent,
    sampling: mondrian_core::ImageSampling,
    frame_seed: i64,
    working_color_space: WorkingColorSpace,
    completed_cpu_nodes: Arc<[EffectGraphNodeId]>,
    transfers: Arc<[HeterogeneousCpuTransferEvidence]>,
    pending_output_token: EffectCompletionToken,
}

/// One exact CPU-frontier value and the pending upload token chain proved by
/// heterogeneous preparation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeterogeneousCpuTransferEvidence {
    cpu_materialization: EffectMaterializationId,
    gpu_materialization: EffectMaterializationId,
    source_format: EffectPlannedValueFormat,
    alpha_admission: EffectAlphaMaterializationAdmission,
    format: EffectValueFormat,
    completed_cpu_token: EffectCompletionToken,
    pending_gpu_input_token: EffectCompletionToken,
}

impl HeterogeneousCpuTransferEvidence {
    /// CPU-resident graph-value materialization returned by the prefix.
    pub const fn cpu_materialization(self) -> EffectMaterializationId {
        self.cpu_materialization
    }

    /// GPU-resident materialization that only the exact upload may publish.
    pub const fn gpu_materialization(self) -> EffectMaterializationId {
        self.gpu_materialization
    }

    /// Exact non-converting value format carried across the transfer.
    pub const fn format(self) -> EffectValueFormat {
        self.format
    }

    /// Producer association declaration before this exact materialization.
    pub const fn source_format(self) -> EffectPlannedValueFormat {
        self.source_format
    }
    /// Plan-owned association admission performed before upload.
    pub const fn alpha_admission(self) -> EffectAlphaMaterializationAdmission {
        self.alpha_admission
    }

    /// CPU producer token that the upload must wait for.
    pub const fn completed_cpu_token(self) -> EffectCompletionToken {
        self.completed_cpu_token
    }

    /// Token that only the completed upload may signal.
    pub const fn pending_gpu_input_token(self) -> EffectCompletionToken {
        self.pending_gpu_input_token
    }
}

/// The device selected by the renderer for this attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectGpuFrameDevice {
    Metal(std::num::NonZeroU64),
    #[cfg(target_os = "windows")]
    Dx12 {
        adapter_luid: std::num::NonZeroU64,
    },
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    Vulkan {
        device_uuid: [u8; 16],
        driver_uuid: [u8; 16],
    },
}

/// Compiler-owned request to deliver the sole GPU consumer's input directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectGpuFrontierRequest {
    graph: [u8; 32],
    producer: EffectGraphNodeId,
    extent: EffectFrameExtent,
    transfer: HeterogeneousCpuTransferEvidence,
    device: EffectGpuFrameDevice,
    max_retained_bytes: usize,
}

impl EffectGpuFrontierRequest {
    pub const fn producer(self) -> EffectGraphNodeId {
        self.producer
    }

    pub const fn extent(self) -> EffectFrameExtent {
        self.extent
    }

    pub const fn transfer(self) -> HeterogeneousCpuTransferEvidence {
        self.transfer
    }

    pub const fn device(self) -> EffectGpuFrameDevice {
        self.device
    }

    /// Physical native output bytes available from the consuming renderer.
    pub const fn max_retained_bytes(self) -> usize {
        self.max_retained_bytes
    }

    /// Apply the renderer's physical headroom to this frame's output offer.
    pub const fn with_max_retained_bytes(mut self, bytes: usize) -> Self {
        self.max_retained_bytes = bytes;
        self
    }

    pub(crate) fn matches(
        self,
        graph: &CompiledEffectGraph,
        node: EffectGraphNodeId,
        extent: EffectFrameExtent,
    ) -> bool {
        self.graph == graph.semantic_fingerprint() && self.producer == node && self.extent == extent
    }
}

/// An owned provider surface whose native pixels still require renderer admission.
/// The original bank validates the metadata and checks the retained charge before
/// this value can leave the invocation. Only the renderer interprets the payload.
pub struct EffectGpuFrontierFrame {
    request: EffectGpuFrontierRequest,
    layout: crate::EffectFloatImageLayout,
    retained_bytes: usize,
    payload: Box<dyn std::any::Any + Send>,
}

impl std::fmt::Debug for EffectGpuFrontierFrame {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EffectGpuFrontierFrame")
            .field("request", &self.request)
            .field("layout", &self.layout)
            .field("retained_bytes", &self.retained_bytes)
            .finish_non_exhaustive()
    }
}

impl EffectGpuFrontierFrame {
    pub fn new(
        request: EffectGpuFrontierRequest,
        layout: crate::EffectFloatImageLayout,
        retained_bytes: usize,
        payload: impl std::any::Any + Send,
    ) -> Self {
        Self {
            request,
            layout,
            retained_bytes,
            payload: Box::new(payload),
        }
    }

    pub const fn request(&self) -> EffectGpuFrontierRequest {
        self.request
    }
    pub const fn layout(&self) -> crate::EffectFloatImageLayout {
        self.layout
    }
    pub const fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }

    /// The renderer consumes the matching native payload. A type mismatch
    /// drops the surface and terminates this transfer.
    pub fn into_payload<T: std::any::Any + Send>(self) -> Option<T> {
        self.payload.downcast::<T>().ok().map(|payload| *payload)
    }
}

pub enum EffectGpuFrontierOutput {
    Cpu(crate::EffectFloatImageOutput),
    Device(EffectGpuFrontierFrame),
}

/// One executable GPU DAG dispatch prepared from the unique graph-value plan.
///
/// Point chains are renderer-neutral shader programs. Blend and ordered
/// MultiInput joins retain their exact materializations, authored mode, and
/// opacity. Other graph-node semantics remain blocked until a production GPU
/// Adapter exists.
#[derive(Debug, Clone)]
pub enum PreparedHeterogeneousGpuDispatch {
    /// One fused unary point chain. A linear whole suffix keeps the existing
    /// one-pass path; a DAG branch can use a one-node chain.
    PointChain {
        /// Exact semantic nodes represented by this dispatch.
        nodes: Arc<[EffectGraphNodeId]>,
        /// Existing GPU materialization consumed by the chain.
        input: EffectMaterializationId,
        /// New GPU materialization produced by the chain.
        output: EffectMaterializationId,
        /// Unique completion dependencies.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token proved by this dispatch.
        signal: EffectCompletionToken,
        /// Backend-neutral point program.
        plan: Arc<CompiledEffectGpuPlan>,
    },
    /// Scene-linear RGB to refined AlphaMask qualifier kernel.
    Qualifier {
        /// Exact semantic DomainEffect node.
        node: EffectGraphNodeId,
        /// Scene-linear input materialization.
        input: EffectMaterializationId,
        /// AlphaMask output materialization.
        output: EffectMaterializationId,
        /// Producer-completion dependency.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token proved by the qualifier dispatch.
        signal: EffectCompletionToken,
        /// Immutable shared qualifier semantics.
        qualifier: Arc<crate::PreparedQualifier>,
    },
    /// Produce a single typed AlphaMask before optional graph feathering.
    KeyMatte {
        /// Exact semantic DomainEffect node.
        node: EffectGraphNodeId,
        /// Scene-linear input materialization.
        input: EffectMaterializationId,
        /// AlphaMask output materialization.
        output: EffectMaterializationId,
        /// Producer-completion dependency.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token proved by the selection dispatch.
        signal: EffectCompletionToken,
        /// Frozen colour or luminance selection.
        producer: crate::GpuMatteSelection,
    },
    /// Separable feather within the AlphaMask domain.
    MatteFeather {
        /// Exact semantic DomainEffect node.
        node: EffectGraphNodeId,
        /// AlphaMask input materialization.
        input: EffectMaterializationId,
        /// AlphaMask output materialization.
        output: EffectMaterializationId,
        /// Producer-completion dependency.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token proved by the feather dispatch.
        signal: EffectCompletionToken,
        /// Shared fractional box controls.
        kernel: crate::box_blur::MatteFeatherKernel,
    },
    /// AlphaMask to opaque black/white working-RGB observation transform.
    MattePreview {
        /// Exact semantic DomainEffect node.
        node: EffectGraphNodeId,
        /// AlphaMask input materialization.
        input: EffectMaterializationId,
        /// Scene-linear output materialization.
        output: EffectMaterializationId,
        /// Producer-completion dependency.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token proved by the preview dispatch.
        signal: EffectCompletionToken,
        /// Whether preview luminance is inverted.
        invert: bool,
    },
    /// Bit-preserving materialization copy for an identity-shaped semantic
    /// node whose output must retain a distinct graph-value lifetime.
    Copy {
        /// Exact semantic node represented by the copy.
        node: EffectGraphNodeId,
        /// Existing GPU materialization copied by the Adapter.
        input: EffectMaterializationId,
        /// New GPU materialization with an independent lifetime.
        output: EffectMaterializationId,
        /// Producer-completion dependency.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token proved by the copy command.
        signal: EffectCompletionToken,
    },
    /// Canonical straight-alpha BlendMode join in scene-linear working space.
    Blend {
        /// Exact semantic Blend node.
        node: EffectGraphNodeId,
        /// Base materialization.
        base: EffectMaterializationId,
        /// Overlay materialization.
        overlay: EffectMaterializationId,
        /// New joined materialization.
        output: EffectMaterializationId,
        /// Both producer-completion dependencies.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token proved by the join.
        signal: EffectCompletionToken,
        /// Authored straight-alpha opacity.
        opacity: f32,
        /// Authored BlendMode evaluated by the shared CPU/GPU algebra.
        blend_mode: BlendMode,
    },
    /// Ordered N-input straight-alpha composition in scene-linear working
    /// space. At least two inputs are required by this GPU execution shape.
    MultiInput {
        /// Exact semantic MultiInput node.
        node: EffectGraphNodeId,
        /// Input materializations in authored evaluation order.
        inputs: Arc<[EffectMaterializationId]>,
        /// New joined materialization.
        output: EffectMaterializationId,
        /// Producer-completion dependencies in the same order as `inputs`.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token proved after the final ordered blend.
        signal: EffectCompletionToken,
        /// Authored straight-alpha opacity applied at every fold step.
        opacity: f32,
        /// Authored BlendMode evaluated by the shared CPU/GPU algebra.
        blend_mode: BlendMode,
    },
    /// Apply one scalar alpha-mask materialization to a scene-linear input.
    Mask {
        /// Exact semantic Mask node.
        node: EffectGraphNodeId,
        /// Scene-linear input materialization whose RGB is preserved.
        input: EffectMaterializationId,
        /// AlphaMask-domain materialization sampled from its alpha channel.
        mask: EffectMaterializationId,
        /// New scene-linear materialization with updated straight alpha.
        output: EffectMaterializationId,
        /// Both producer-completion dependencies in input/mask order.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token proved by the Mask dispatch.
        signal: EffectCompletionToken,
        /// Whether the sampled matte is inverted before applying the operation.
        invert: bool,
        /// Canonical authored alpha combination operation.
        mask_op: crate::mask::MaskOp,
    },
    /// Sample a graph-local AlphaMask with the native Fill spatial kernel.
    FillMatte {
        /// Exact semantic auxiliary node.
        node: EffectGraphNodeId,
        /// Scene-linear input materialization.
        input: EffectMaterializationId,
        /// Independent alpha-mask materialization.
        mask: EffectMaterializationId,
        /// New scene-linear materialization on the primary grid.
        output: EffectMaterializationId,
        /// Producer completion dependencies in input/mask order.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token for the spatial draw.
        signal: EffectCompletionToken,
        /// Native auxiliary spatial pass with a graph-local matte.
        pass: crate::EffectGpuSpatialPass,
    },
    /// Sample a graph-local picture with the Channel Combiner spatial kernel.
    ChannelCombinerLayer {
        /// Exact semantic auxiliary node.
        node: EffectGraphNodeId,
        /// Scene-linear input materialization.
        input: EffectMaterializationId,
        /// Independent scene-linear source materialization.
        auxiliary: EffectMaterializationId,
        /// New scene-linear materialization on the primary grid.
        output: EffectMaterializationId,
        /// Producer completions in primary/auxiliary order.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token for the spatial draw.
        signal: EffectCompletionToken,
        /// Native auxiliary spatial pass with a graph-local picture.
        pass: crate::EffectGpuSpatialPass,
    },
    /// Set primary coverage using a graph-local picture.
    SetMatte {
        node: EffectGraphNodeId,
        input: EffectMaterializationId,
        auxiliary: EffectMaterializationId,
        output: EffectMaterializationId,
        waits: Arc<[EffectCompletionToken]>,
        signal: EffectCompletionToken,
        pass: crate::EffectGpuSpatialPass,
    },
    /// Remap the primary using a graph-local picture.
    DisplacementMap {
        /// Exact semantic auxiliary node.
        node: EffectGraphNodeId,
        /// Scene-linear input materialization.
        input: EffectMaterializationId,
        /// Independent scene-linear map materialization.
        auxiliary: EffectMaterializationId,
        /// New scene-linear materialization on the primary grid.
        output: EffectMaterializationId,
        /// Producer completions in primary/map order.
        waits: Arc<[EffectCompletionToken]>,
        /// Completion token for the spatial draw.
        signal: EffectCompletionToken,
        /// Fixed-grid native displacement pass.
        pass: crate::EffectGpuSpatialPass,
    },
    /// Refract the primary through a graph-local height source.
    GlassMap {
        node: EffectGraphNodeId,
        input: EffectMaterializationId,
        auxiliary: EffectMaterializationId,
        output: EffectMaterializationId,
        waits: Arc<[EffectCompletionToken]>,
        signal: EffectCompletionToken,
        pass: crate::EffectGpuSpatialPass,
    },
    /// Blur the primary using a graph-local direction map.
    VectorBlurMap {
        node: EffectGraphNodeId,
        input: EffectMaterializationId,
        auxiliary: EffectMaterializationId,
        output: EffectMaterializationId,
        waits: Arc<[EffectCompletionToken]>,
        signal: EffectCompletionToken,
        pass: crate::EffectGpuSpatialPass,
    },
    /// Defocus the primary using a graph-local focus map.
    CameraLensBlurMap {
        node: EffectGraphNodeId,
        input: EffectMaterializationId,
        auxiliary: EffectMaterializationId,
        output: EffectMaterializationId,
        waits: Arc<[EffectCompletionToken]>,
        signal: EffectCompletionToken,
        pass: crate::EffectGpuSpatialPass,
    },
    /// Use original numeric media samples without interpreting them as color.
    DataPlane {
        node: EffectGraphNodeId,
        input: EffectMaterializationId,
        auxiliary: EffectMaterializationId,
        output: EffectMaterializationId,
        waits: Arc<[EffectCompletionToken]>,
        signal: EffectCompletionToken,
        pass: crate::EffectGpuSpatialPass,
    },
    /// Project the primary using a graph-local reflection map.
    SurfaceProjection {
        node: EffectGraphNodeId,
        input: EffectMaterializationId,
        auxiliary: EffectMaterializationId,
        output: EffectMaterializationId,
        waits: Arc<[EffectCompletionToken]>,
        signal: EffectCompletionToken,
        pass: crate::EffectGpuSpatialPass,
    },
    /// Illuminate the primary using a graph-local bump map.
    LightingEffectsMap {
        node: EffectGraphNodeId,
        input: EffectMaterializationId,
        auxiliary: EffectMaterializationId,
        output: EffectMaterializationId,
        waits: Arc<[EffectCompletionToken]>,
        signal: EffectCompletionToken,
        pass: crate::EffectGpuSpatialPass,
    },
    /// Combine two AlphaMask-domain materializations.
    MaskCombine {
        node: EffectGraphNodeId,
        left: EffectMaterializationId,
        right: EffectMaterializationId,
        output: EffectMaterializationId,
        waits: Arc<[EffectCompletionToken]>,
        signal: EffectCompletionToken,
        mask_op: crate::MaskCombineMode,
    },
    /// Mix base/graded working RGB through an AlphaMask-domain materialization.
    MatteMix {
        node: EffectGraphNodeId,
        base: EffectMaterializationId,
        graded: EffectMaterializationId,
        matte: EffectMaterializationId,
        amount: f32,
        output: EffectMaterializationId,
        waits: Arc<[EffectCompletionToken]>,
        signal: EffectCompletionToken,
    },
    /// Compare two device-resident pictures inside a source-pixel window.
    PreviewWindow {
        node: EffectGraphNodeId,
        original: EffectMaterializationId,
        processed: EffectMaterializationId,
        window: crate::EffectPreviewWindow,
        output: EffectMaterializationId,
        waits: Arc<[EffectCompletionToken]>,
        signal: EffectCompletionToken,
    },
    /// Annotate the accepted sample windows on their decoded texture.
    GrainSampleBoxes {
        node: EffectGraphNodeId,
        input: EffectMaterializationId,
        boxes: Arc<crate::grain_calibration::GrainSampleBoxes>,
        output: EffectMaterializationId,
        waits: Arc<[EffectCompletionToken]>,
        signal: EffectCompletionToken,
    },
}

impl PreparedHeterogeneousGpuDispatch {
    /// New output materialization.
    pub const fn output(&self) -> EffectMaterializationId {
        match self {
            Self::PointChain { output, .. }
            | Self::Qualifier { output, .. }
            | Self::KeyMatte { output, .. }
            | Self::MatteFeather { output, .. }
            | Self::MattePreview { output, .. }
            | Self::Copy { output, .. }
            | Self::Blend { output, .. }
            | Self::MultiInput { output, .. }
            | Self::Mask { output, .. }
            | Self::FillMatte { output, .. }
            | Self::ChannelCombinerLayer { output, .. }
            | Self::SetMatte { output, .. }
            | Self::DisplacementMap { output, .. }
            | Self::GlassMap { output, .. }
            | Self::VectorBlurMap { output, .. }
            | Self::CameraLensBlurMap { output, .. }
            | Self::DataPlane { output, .. }
            | Self::SurfaceProjection { output, .. }
            | Self::LightingEffectsMap { output, .. }
            | Self::MaskCombine { output, .. }
            | Self::MatteMix { output, .. }
            | Self::PreviewWindow { output, .. }
            | Self::GrainSampleBoxes { output, .. } => *output,
        }
    }

    /// Completion dependencies.
    pub fn waits(&self) -> &[EffectCompletionToken] {
        match self {
            Self::PointChain { waits, .. }
            | Self::Qualifier { waits, .. }
            | Self::KeyMatte { waits, .. }
            | Self::MatteFeather { waits, .. }
            | Self::MattePreview { waits, .. }
            | Self::Copy { waits, .. }
            | Self::Blend { waits, .. }
            | Self::MultiInput { waits, .. }
            | Self::Mask { waits, .. }
            | Self::FillMatte { waits, .. }
            | Self::ChannelCombinerLayer { waits, .. }
            | Self::SetMatte { waits, .. }
            | Self::DisplacementMap { waits, .. }
            | Self::GlassMap { waits, .. }
            | Self::VectorBlurMap { waits, .. }
            | Self::CameraLensBlurMap { waits, .. }
            | Self::DataPlane { waits, .. }
            | Self::SurfaceProjection { waits, .. }
            | Self::LightingEffectsMap { waits, .. }
            | Self::MaskCombine { waits, .. }
            | Self::MatteMix { waits, .. }
            | Self::PreviewWindow { waits, .. }
            | Self::GrainSampleBoxes { waits, .. } => waits,
        }
    }

    /// Completion token produced by this dispatch.
    pub const fn signal(&self) -> EffectCompletionToken {
        match self {
            Self::PointChain { signal, .. }
            | Self::Qualifier { signal, .. }
            | Self::KeyMatte { signal, .. }
            | Self::MatteFeather { signal, .. }
            | Self::MattePreview { signal, .. }
            | Self::Copy { signal, .. }
            | Self::Blend { signal, .. }
            | Self::MultiInput { signal, .. }
            | Self::Mask { signal, .. }
            | Self::FillMatte { signal, .. }
            | Self::ChannelCombinerLayer { signal, .. }
            | Self::SetMatte { signal, .. }
            | Self::DisplacementMap { signal, .. }
            | Self::GlassMap { signal, .. }
            | Self::VectorBlurMap { signal, .. }
            | Self::CameraLensBlurMap { signal, .. }
            | Self::DataPlane { signal, .. }
            | Self::SurfaceProjection { signal, .. }
            | Self::LightingEffectsMap { signal, .. }
            | Self::MaskCombine { signal, .. }
            | Self::MatteMix { signal, .. }
            | Self::PreviewWindow { signal, .. }
            | Self::GrainSampleBoxes { signal, .. } => *signal,
        }
    }

    fn append_nodes(&self, output: &mut Vec<EffectGraphNodeId>) {
        match self {
            Self::PointChain { nodes, .. } => output.extend(nodes.iter().copied()),
            Self::Qualifier { node, .. }
            | Self::KeyMatte { node, .. }
            | Self::MatteFeather { node, .. }
            | Self::MattePreview { node, .. }
            | Self::Copy { node, .. }
            | Self::Blend { node, .. }
            | Self::MultiInput { node, .. }
            | Self::Mask { node, .. }
            | Self::FillMatte { node, .. }
            | Self::ChannelCombinerLayer { node, .. }
            | Self::SetMatte { node, .. }
            | Self::DisplacementMap { node, .. }
            | Self::GlassMap { node, .. }
            | Self::VectorBlurMap { node, .. }
            | Self::CameraLensBlurMap { node, .. }
            | Self::DataPlane { node, .. }
            | Self::SurfaceProjection { node, .. }
            | Self::LightingEffectsMap { node, .. }
            | Self::MaskCombine { node, .. }
            | Self::MatteMix { node, .. }
            | Self::PreviewWindow { node, .. }
            | Self::GrainSampleBoxes { node, .. } => output.push(*node),
        }
    }

    fn try_for_each_input<E>(
        &self,
        mut visit: impl FnMut(EffectMaterializationId) -> Result<(), E>,
    ) -> Result<(), E> {
        match self {
            Self::PointChain { input, .. }
            | Self::Qualifier { input, .. }
            | Self::KeyMatte { input, .. }
            | Self::MatteFeather { input, .. }
            | Self::MattePreview { input, .. }
            | Self::GrainSampleBoxes { input, .. }
            | Self::Copy { input, .. } => visit(*input)?,
            Self::Blend { base, overlay, .. } => {
                visit(*base)?;
                visit(*overlay)?;
            }
            Self::MultiInput { inputs, .. } => {
                for input in inputs.iter().copied() {
                    visit(input)?;
                }
            }
            Self::Mask { input, mask, .. }
            | Self::FillMatte { input, mask, .. }
            | Self::ChannelCombinerLayer { input, auxiliary: mask, .. }
            | Self::SetMatte { input, auxiliary: mask, .. }
            | Self::DisplacementMap { input, auxiliary: mask, .. }
            | Self::GlassMap { input, auxiliary: mask, .. }
            | Self::VectorBlurMap { input, auxiliary: mask, .. }
            | Self::CameraLensBlurMap { input, auxiliary: mask, .. }
            | Self::DataPlane { input, auxiliary: mask, .. }
            | Self::SurfaceProjection { input, auxiliary: mask, .. }
            | Self::LightingEffectsMap { input, auxiliary: mask, .. } => {
                visit(*input)?;
                visit(*mask)?;
            }
            Self::MaskCombine { left, right, .. } => {
                visit(*left)?;
                visit(*right)?;
            }
            Self::MatteMix { base, graded, matte, .. } => {
                visit(*base)?;
                visit(*graded)?;
                visit(*matte)?;
            }
            Self::PreviewWindow { original, processed, .. } => {
                visit(*original)?;
                visit(*processed)?;
            }
        }
        Ok(())
    }
}

/// One GPU dispatch or exact materialization retirement.
#[derive(Debug, Clone)]
pub enum PreparedHeterogeneousGpuStep {
    /// Record one prepared GPU dispatch.
    Dispatch(PreparedHeterogeneousGpuDispatch),
    /// Retire an actual GPU materialization after its final scheduled use.
    Release {
        /// Plan-local materialization identity.
        materialization: EffectMaterializationId,
        /// Completion token of the final consumer.
        after: EffectCompletionToken,
    },
}

/// Executable GPU suffix derived from one immutable graph-value plan.
#[derive(Debug, Clone)]
pub struct PreparedHeterogeneousGpuSuffix {
    input_materializations: Arc<[EffectMaterializationId]>,
    output_materialization: EffectMaterializationId,
    steps: Arc<[PreparedHeterogeneousGpuStep]>,
    node_ids: Arc<[EffectGraphNodeId]>,
}

impl PreparedHeterogeneousGpuSuffix {
    /// Uploaded CPU-frontier materializations consumed by the suffix.
    pub fn input_materializations(&self) -> &[EffectMaterializationId] {
        &self.input_materializations
    }

    /// Final GPU materialization returned by the suffix.
    pub const fn output_materialization(&self) -> EffectMaterializationId {
        self.output_materialization
    }

    /// Deterministic dispatch/release schedule.
    pub fn steps(&self) -> &[PreparedHeterogeneousGpuStep] {
        &self.steps
    }

    /// Exact semantic GPU nodes in compiled topology order.
    pub fn node_ids(&self) -> &[EffectGraphNodeId] {
        &self.node_ids
    }
}

impl HeterogeneousCpuCompletionEvidence {
    /// Compiled graph whose CPU prefix completed.
    pub const fn graph_fingerprint(&self) -> [u8; 32] {
        self.graph_fingerprint
    }

    /// Caller-owned execution generation observed on the Session.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Exact frame extent.
    pub const fn frame_extent(&self) -> EffectFrameExtent {
        self.frame_extent
    }

    /// Actual CPU value sampling carried by this runtime completion.
    pub const fn sampling(&self) -> mondrian_core::ImageSampling {
        self.sampling
    }

    /// Frame seed used by deterministic/frame-seeded operations.
    pub const fn frame_seed(&self) -> i64 {
        self.frame_seed
    }

    /// Exact working-space identity represented by the CPU pixels.
    pub const fn working_color_space(&self) -> WorkingColorSpace {
        self.working_color_space
    }

    /// Exact CPU nodes completed in compiled topology order.
    pub fn completed_cpu_nodes(&self) -> &[EffectGraphNodeId] {
        &self.completed_cpu_nodes
    }

    /// Exact CPU-frontier/upload token chains in deterministic plan order.
    pub fn transfers(&self) -> &[HeterogeneousCpuTransferEvidence] {
        &self.transfers
    }

    /// Final graph-output token that remains unproved.
    pub const fn pending_output_token(&self) -> EffectCompletionToken {
        self.pending_output_token
    }
}

/// CPU pixels plus the exact GPU continuation that must consume them.
///
/// This type intentionally exposes no whole-graph CPU fallback. After a caller
/// accepts this completion it must either submit the explicit transfer/GPU
/// continuation or terminate the heterogeneous attempt with typed evidence.
#[derive(Debug)]
pub struct PreparedHeterogeneousCpuCompletion {
    boundary_values: Vec<PreparedHeterogeneousCpuBoundaryValue>,
    execution_plan: Arc<CompiledEffectValueExecutionPlan>,
    gpu_suffix: Arc<PreparedHeterogeneousGpuSuffix>,
    evidence: HeterogeneousCpuCompletionEvidence,
    feedback: crate::EffectProcessorFeedbackBatch,
}

/// One boundary value in its actual storage. A native surface carries its
/// producer association until the receiving renderer admits the transfer.
#[derive(Debug)]
#[cfg_attr(
    not(target_os = "macos"),
    expect(
        clippy::large_enum_variant,
        reason = "The device payload is already boxed. Keep its transfer metadata inline to avoid a second allocation per surface."
    )
)]
pub enum HeterogeneousFrontierFrame {
    Cpu(crate::EffectFloatFrame),
    Device(EffectGpuFrontierFrame),
}

impl HeterogeneousFrontierFrame {
    fn retained_bytes(&self) -> usize {
        match self {
            Self::Cpu(frame) => frame.retained_bytes(),
            Self::Device(frame) => frame.retained_bytes(),
        }
    }
}

/// One completed producer and its exact pending GPU materialization.
#[derive(Debug)]
pub struct PreparedHeterogeneousCpuBoundaryValue {
    transfer: HeterogeneousCpuTransferEvidence,
    frame: HeterogeneousFrontierFrame,
}

impl PreparedHeterogeneousCpuBoundaryValue {
    pub const fn transfer(&self) -> HeterogeneousCpuTransferEvidence {
        self.transfer
    }

    pub fn cpu_frame(&self) -> Option<crate::EffectFloatFrameView<'_>> {
        match &self.frame {
            HeterogeneousFrontierFrame::Cpu(frame) => Some(frame.view()),
            HeterogeneousFrontierFrame::Device(_) => None,
        }
    }

    pub fn extent(&self) -> EffectFrameExtent {
        match &self.frame {
            HeterogeneousFrontierFrame::Cpu(frame) => frame.extent(),
            HeterogeneousFrontierFrame::Device(frame) => frame.request().extent(),
        }
    }

    pub fn sampling(&self) -> mondrian_core::ImageSampling {
        match &self.frame {
            HeterogeneousFrontierFrame::Cpu(frame) => frame.sampling(),
            HeterogeneousFrontierFrame::Device(frame) => frame.layout().sampling(),
        }
    }

    pub fn device_frame(&self) -> Option<&EffectGpuFrontierFrame> {
        match &self.frame {
            HeterogeneousFrontierFrame::Cpu(_) => None,
            HeterogeneousFrontierFrame::Device(frame) => Some(frame),
        }
    }

    pub fn into_parts(self) -> (HeterogeneousCpuTransferEvidence, HeterogeneousFrontierFrame) {
        (self.transfer, self.frame)
    }
}

/// Cooperative stop requested by the execution attempt that owns a CPU
/// prefix.
///
/// The Effect Module does not sample a global clock or infer generation
/// validity. A scheduler injects those decisions through
/// [`PreparedHeterogeneousEffectWork::execute_cpu_prefix_with_checkpoint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeterogeneousCpuExecutionStopReason {
    /// The immutable execution generation was canceled or superseded.
    Canceled,
    /// The caller's authoritative monotonic deadline expired.
    DeadlineExpired,
}

impl PreparedHeterogeneousCpuCompletion {
    /// Bounded processor facts from this actual CPU prefix and its owned lease.
    pub fn processor_feedback(
        &self,
    ) -> impl Iterator<Item = &crate::EffectProcessorFeedbackReceipt> {
        self.feedback.iter()
    }
    /// Move actual bounded facts without cloning pixels or keeping a processor.
    pub fn take_processor_feedback(&mut self) -> crate::EffectProcessorFeedbackBatch {
        std::mem::take(&mut self.feedback)
    }

    /// Atomically completed CPU-frontier values in deterministic transfer order.
    pub fn boundary_values(&self) -> &[PreparedHeterogeneousCpuBoundaryValue] {
        &self.boundary_values
    }

    /// Complete immutable graph-value plan whose CPU prefix completed.
    ///
    /// The receiving Adapter can recover the exact transfer residency,
    /// materialization identities, waits, releases, and GPU dispatch tokens
    /// without rebuilding a route.
    pub fn execution_plan(&self) -> &CompiledEffectValueExecutionPlan {
        &self.execution_plan
    }

    /// Exact GPU DAG suffix consuming the uploaded pixels.
    pub fn gpu_suffix(&self) -> &PreparedHeterogeneousGpuSuffix {
        &self.gpu_suffix
    }

    /// Completed and still-pending token evidence.
    pub const fn evidence(&self) -> &HeterogeneousCpuCompletionEvidence {
        &self.evidence
    }

    /// Consume the handoff into Adapter-owned parts.
    pub fn into_parts(
        self,
    ) -> (
        Vec<PreparedHeterogeneousCpuBoundaryValue>,
        Arc<CompiledEffectValueExecutionPlan>,
        Arc<PreparedHeterogeneousGpuSuffix>,
        HeterogeneousCpuCompletionEvidence,
    ) {
        (
            self.boundary_values,
            self.execution_plan,
            self.gpu_suffix,
            self.evidence,
        )
    }
}

/// Why the executable CPU-DAG-prefix/GPU-DAG-suffix route cannot be prepared or run.
#[derive(Debug, thiserror::Error)]
pub enum PreparedHeterogeneousEffectWorkError {
    /// A retained CPU value cannot enter its plan-owned materialization seam.
    #[error(transparent)]
    FrameContract(#[from] crate::EffectFloatFrameError),
    /// Graph-value planning failed before any pixel execution.
    #[error(transparent)]
    Planning(#[from] EffectGraphExecutionPlanError),
    /// A bound custom Float32 processor failed without publishing staged pixels.
    #[error(transparent)]
    CustomProcessor(#[from] crate::EffectExecutionError),
    /// Mask Path Stroke layout preparation or application failed.
    #[error(transparent)]
    MaskPathStroke(crate::mask_path_stroke::MaskPathStrokeError),
    /// Particle layout preparation or application failed.
    #[error(transparent)]
    ParticleSystem(crate::particle_system::ParticleError),
    /// The point overlay did not fit the raster or its execution budget.
    #[error(transparent)]
    PointTrails(crate::point_trails::PointTrailsError),
    /// A bounded motion resampling map could not be applied.
    #[error(transparent)]
    MotionWarp(crate::motion_warp::MotionWarpError),
    /// A frozen named OCIO processor failed.
    #[error(transparent)]
    OcioColorSpaceTransform(crate::OcioColorSpaceTransformError),
    /// Auto Correct admission or Float32 frame execution failed.
    #[error(transparent)]
    AutoCorrect(crate::AutoCorrectError),
    /// Shadow/Highlight admission or Float32 frame execution failed.
    #[error(transparent)]
    ShadowHighlight(crate::ShadowHighlightError),
    /// Paint Bucket admission or Float32 frame execution failed.
    #[error(transparent)]
    PaintBucket(crate::PaintBucketError),
    /// Pixel Polly admission or Float32 frame execution failed.
    #[error(transparent)]
    PixelPolly(crate::PixelPollyError),
    /// Ball Action admission or Float32 frame execution failed.
    #[error(transparent)]
    BallAction(crate::BallActionError),
    /// Plasma admission or Float32 frame execution failed.
    #[error(transparent)]
    Plasma(crate::PlasmaError),
    /// Vegas admission or Float32 frame execution failed.
    #[error(transparent)]
    Vegas(crate::VegasError),
    /// A Glass node failed while producing its complete CPU materialization.
    #[error("heterogeneous Glass execution failed: {0:?}")]
    Glass(crate::EffectFloatExecutionError),
    /// A Vector Blur node failed while producing its complete CPU materialization.
    #[error("heterogeneous Vector Blur execution failed: {0:?}")]
    VectorBlur(crate::EffectFloatExecutionError),
    /// A Camera Lens Blur node could not materialize its Float32 output.
    #[error("heterogeneous Camera Lens Blur execution failed: {0:?}")]
    CameraLensBlur(crate::EffectFloatExecutionError),
    /// A environment projection node could not materialize its Float32 output.
    #[error("heterogeneous environment projection execution failed: {0:?}")]
    EnvironmentMap(crate::EffectFloatExecutionError),
    /// A surface projection node could not materialize its Float32 output.
    #[error("heterogeneous surface projection execution failed: {0:?}")]
    SurfaceMap(crate::EffectFloatExecutionError),
    /// A Lighting Effects node could not materialize its Float32 output.
    #[error("heterogeneous Lighting Effects execution failed: {0:?}")]
    LightingEffects(crate::EffectFloatExecutionError),
    /// An Advanced Lightning node could not materialize its Float32 output.
    #[error("heterogeneous Advanced Lightning execution failed: {0:?}")]
    AdvancedLightning(crate::EffectFloatExecutionError),
    /// The Paint node could not produce a full Float32 raster.
    #[error("heterogeneous Paint execution failed: {0:?}")]
    Paint(crate::EffectFloatExecutionError),
    /// The Liquify node could not produce a full Float32 raster.
    #[error("heterogeneous Liquify execution failed: {0:?}")]
    Liquify(crate::EffectFloatExecutionError),
    /// The repair node could not produce a full Float32 raster.
    #[error("heterogeneous Dead Pixel Fixer execution failed: {0:?}")]
    DeadPixelFixer(crate::EffectFloatExecutionError),
    /// Film Damage could not prepare its complete output raster.
    #[error("heterogeneous Film Damage execution failed: {0:?}")]
    FilmDamage(crate::EffectFloatExecutionError),
    /// The selected graph route is valid but outside the executable vertical slice.
    #[error(
        "effect heterogeneous route is not the supported CPU-F32 DAG to GPU-F32 DAG-suffix shape: {reason}"
    )]
    UnsupportedRouteShape {
        /// Stable diagnostic label.
        reason: &'static str,
    },
    /// One exact GPU point dispatch cannot be lowered.
    #[error(transparent)]
    GpuPlan(#[from] EffectGpuPlanBlocker),
    /// Synthetic Mask geometry or raster preparation failed before CPU
    /// completion could be proved.
    #[error(transparent)]
    MaskRaster(#[from] crate::MaskRasterError),
    /// The caller did not bind the expected execution generation.
    #[error(
        "effect execution Session generation mismatch: expected {expected}, observed {observed:?}"
    )]
    SessionGenerationMismatch {
        /// Required caller generation.
        expected: u64,
        /// Current Session generation.
        observed: Option<u64>,
    },
    /// The owning execution attempt stopped cooperatively before it could
    /// prove CPU completion.
    #[error("heterogeneous CPU prefix generation {generation} stopped: {reason:?}")]
    ExecutionStopped {
        /// Caller-owned execution generation.
        generation: u64,
        /// Exact scheduler decision observed at a checkpoint.
        reason: HeterogeneousCpuExecutionStopReason,
    },
    /// Caller-supplied pixels do not match the prepared extent.
    #[error("heterogeneous CPU input contains {actual} pixels; expected {expected}")]
    InputSizeMismatch {
        /// Checked required pixels.
        expected: usize,
        /// Supplied pixels.
        actual: usize,
    },
    /// The Session's transient working budget cannot hold the CPU prefix output.
    #[error("heterogeneous CPU prefix requires {required} bytes; Session permits {limit}")]
    WorkingBudgetExceeded {
        /// Required output bytes.
        required: usize,
        /// Session limit.
        limit: usize,
    },
    /// Runtime Mask preparation exceeded the deterministic amount derived
    /// from the same immutable graph during route preparation.
    #[error(
        "heterogeneous Mask resources changed after preparation: planned={planned}, actual={actual}"
    )]
    MaskResourceContractMismatch {
        /// Conservative prepared geometry plus row scratch bytes.
        planned: usize,
        /// Runtime preparation result from the same graph.
        actual: usize,
    },
    /// A prepared CPU node disappeared or no longer forms the exact chain.
    #[error("heterogeneous CPU prefix graph contract changed at node {node:?}")]
    InvalidCpuPrefix {
        /// First invalid node.
        node: EffectGraphNodeId,
    },
    /// The scalar Float32 implementation cannot execute one selected CPU node.
    #[error("heterogeneous CPU prefix node {node:?} has no Float32 implementation")]
    UnsupportedCpuOperation {
        /// Unsupported node.
        node: EffectGraphNodeId,
    },
    /// Checked pixel-size arithmetic overflowed the host address space.
    #[error("heterogeneous CPU input size overflowed")]
    InputSizeOverflow,
}

crate::adjustment::impl_render_op_error!(PreparedHeterogeneousEffectWorkError);

impl PreparedHeterogeneousEffectWorkError {
    pub fn exclusive_instance_wait(&self) -> Option<mondrian_core::EffectProcessorOwnerId> {
        match self {
            Self::CustomProcessor(error) => error.exclusive_instance_wait(),
            _ => None,
        }
    }

    /// Preserve the canonical recoverable disposition through this route.
    pub fn processor_blocked(
        &self,
    ) -> Option<&std::sync::Arc<crate::EffectProcessorFeedbackReceipt>> {
        match self {
            Self::CustomProcessor(error) => error.processor_blocked(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct PreparedCpuGraphDispatch {
    output_format: EffectPlannedValueFormat,
    node: EffectGraphNodeId,
    inputs: Arc<[EffectMaterializationId]>,
    output: EffectMaterializationId,
}

fn heterogeneous_effect_shape_identity(
    compiled: &CompiledEffectGraph,
    plan: &CompiledEffectValueExecutionPlan,
    cpu_nodes: &[EffectGraphNodeId],
    gpu_nodes: &[EffectGraphNodeId],
) -> Result<HeterogeneousEffectShapeIdentity, PreparedHeterogeneousEffectWorkError> {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.heterogeneous-effect-shape");
    hasher.update(HETEROGENEOUS_EFFECT_SHAPE_SCHEMA_VERSION.to_le_bytes());
    hasher.update((plan.materializations().len() as u64).to_le_bytes());
    for materialization in plan.materializations() {
        hasher.update(materialization.id().get().to_le_bytes());
        hasher.update(materialization.value().0.to_le_bytes());
        hash_effect_residency(&mut hasher, materialization.residency());
        hasher.update(materialization.completion().get().to_le_bytes());
    }
    hasher.update((plan.steps().len() as u64).to_le_bytes());
    for step in plan.steps() {
        match step {
            EffectGraphExecutionStep::Dispatch {
                node,
                lane,
                backend,
                precision,
                inputs,
                output,
                waits,
                signal,
            } => {
                hasher.update([1]);
                hasher.update(node.0.to_le_bytes());
                hasher.update(lane.get().to_le_bytes());
                hasher.update([effect_backend_tag(*backend)]);
                hasher.update([effect_precision_tag(*precision)]);
                hasher.update((inputs.len() as u64).to_le_bytes());
                for input in inputs.iter() {
                    hasher.update(input.get().to_le_bytes());
                }
                hasher.update(output.get().to_le_bytes());
                hasher.update((waits.len() as u64).to_le_bytes());
                for wait in waits.iter() {
                    hasher.update(wait.get().to_le_bytes());
                }
                hasher.update(signal.get().to_le_bytes());
            }
            EffectGraphExecutionStep::Transfer {
                value,
                input,
                output,
                alpha_admission,
                from,
                to,
                wait,
                signal,
            } => {
                hasher.update([2]);
                hasher.update(value.0.to_le_bytes());
                hasher.update(input.get().to_le_bytes());
                hasher.update(output.get().to_le_bytes());
                hasher.update([match alpha_admission {
                    EffectAlphaMaterializationAdmission::Preserve => 0,
                    EffectAlphaMaterializationAdmission::FiniteStraightCoverage => 1,
                }]);
                hash_effect_residency(&mut hasher, *from);
                hash_effect_residency(&mut hasher, *to);
                hasher.update(wait.get().to_le_bytes());
                hasher.update(signal.get().to_le_bytes());
            }
            EffectGraphExecutionStep::Release { materialization, after } => {
                hasher.update([3]);
                hasher.update(materialization.get().to_le_bytes());
                hasher.update(after.get().to_le_bytes());
            }
        }
    }
    hasher.update((cpu_nodes.len() as u64).to_le_bytes());
    for node in cpu_nodes {
        hasher.update(node.0.to_le_bytes());
        hash_effect_operation_shape(&mut hasher, compiled, *node)?;
    }
    hasher.update((gpu_nodes.len() as u64).to_le_bytes());
    for node in gpu_nodes {
        hasher.update(node.0.to_le_bytes());
        hash_effect_operation_shape(&mut hasher, compiled, *node)?;
    }
    Ok(HeterogeneousEffectShapeIdentity(hasher.finalize().into()))
}

fn hash_effect_residency(hasher: &mut Sha256, residency: EffectValueResidency) {
    hasher.update(residency.lane().get().to_le_bytes());
    hasher.update([effect_precision_tag(residency.format().precision())]);
    hash_effect_domain(hasher, residency.format().domain());
    match residency.format().alpha() {
        EffectPlannedAlpha::Exact(alpha) => hasher.update([0, alpha.identity_code()]),
        EffectPlannedAlpha::Negotiated(formats) => hasher.update([1, formats.identity_code()]),
    }
}

fn hash_effect_domain(hasher: &mut Sha256, domain: EffectColorDomain) {
    match domain {
        EffectColorDomain::SceneLinearRgb => hasher.update([1]),
        EffectColorDomain::LogPerceptualRgb { color_space } => {
            hasher.update([2, color_space_tag(color_space)]);
        }
        EffectColorDomain::DisplayLinearRgb { color_space } => {
            hasher.update([3, color_space_tag(color_space)]);
        }
        EffectColorDomain::DisplayEncodedRgb { color_space } => {
            hasher.update([4, color_space_tag(color_space)]);
        }
        EffectColorDomain::Data => hasher.update([5]),
        EffectColorDomain::AlphaMask => hasher.update([6]),
    };
}

const fn effect_backend_tag(backend: EffectProcessingBackend) -> u8 {
    match backend {
        EffectProcessingBackend::Cpu => 1,
        EffectProcessingBackend::Gpu => 2,
        EffectProcessingBackend::ExternalProcessor => 3,
    }
}

const fn effect_precision_tag(precision: EffectWorkingPrecision) -> u8 {
    match precision {
        EffectWorkingPrecision::NormalizedU8 => 1,
        EffectWorkingPrecision::Float16 => 2,
        EffectWorkingPrecision::Float32 => 3,
    }
}

const fn color_space_tag(color_space: ColorSpace) -> u8 {
    match color_space {
        ColorSpace::Rec709 => 1,
        ColorSpace::Rec601Pal => 2,
        ColorSpace::Rec601Ntsc => 3,
        ColorSpace::Rec2100Hlg => 4,
        ColorSpace::Rec2100Pq => 5,
        ColorSpace::Srgb => 6,
        ColorSpace::Rec2020 => 7,
        ColorSpace::DisplayP3 => 8,
        ColorSpace::LinearRec709 => 9,
        ColorSpace::LinearRec2020 => 10,
        ColorSpace::LinearP3D65 => 11,
        ColorSpace::Aces2065_1 => 12,
        ColorSpace::AcesCg => 13,
        ColorSpace::AcesCct => 14,
        ColorSpace::AppleLogBt2020 => 15,
        ColorSpace::SonySLog2SGamut => 16,
        ColorSpace::SonySLog3SGamut3 => 17,
        ColorSpace::SonySLog3SGamut3Cine => 18,
        ColorSpace::ArriLogC3WideGamut3 => 19,
        ColorSpace::ArriLogC4WideGamut4 => 20,
        ColorSpace::CanonLog2CinemaGamutD55 => 21,
        ColorSpace::CanonLog3CinemaGamutD55 => 22,
        ColorSpace::PanasonicVLogVGamut => 23,
        ColorSpace::RedLog3G10WideGamutRgb => 24,
        ColorSpace::BlackmagicFilmWideGamutGen5 => 25,
        ColorSpace::DjiDLogDGamut => 26,
        ColorSpace::DavinciIntermediateWideGamut => 27,
    }
}

fn hash_effect_operation_shape(
    hasher: &mut Sha256,
    compiled: &CompiledEffectGraph,
    node_id: EffectGraphNodeId,
) -> Result<(), PreparedHeterogeneousEffectWorkError> {
    let node = compiled.graph().node(node_id).ok_or(
        PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
            reason: "shape_identity_node_missing",
        },
    )?;
    match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op, .. } => {
            hasher.update([1, effect_operation_shape_tag(op)]);
        }
        EffectGraphNodeKind::DomainEffect { op, .. } => {
            hasher.update([2, effect_operation_shape_tag(op)]);
        }
        EffectGraphNodeKind::Blend { .. } => hasher.update([3]),
        EffectGraphNodeKind::Mask { .. } => hasher.update([4]),
        EffectGraphNodeKind::MaskSource { .. } => hasher.update([5]),
        EffectGraphNodeKind::MultiInput { .. } => hasher.update([6]),
        EffectGraphNodeKind::MaskCombine { .. } => hasher.update([7]),
        EffectGraphNodeKind::MatteMix { .. } => hasher.update([8]),
        EffectGraphNodeKind::PreviewWindow { .. } => hasher.update([11]),
        EffectGraphNodeKind::GrainSampleBoxes { .. } => hasher.update([12]),
        EffectGraphNodeKind::AuxiliaryEffect {
            op: op @ EffectRenderOp::Fill { .. },
            role: crate::AuxiliaryRole::Matte,
            sampling,
            output_matte,
            ..
        }
        | EffectGraphNodeKind::AuxiliaryEffect {
            op: op @ (EffectRenderOp::ChannelCombiner { .. } | EffectRenderOp::SetMatte { .. }),
            role: crate::AuxiliaryRole::Layer,
            sampling,
            output_matte,
            ..
        }
        | EffectGraphNodeKind::AuxiliaryEffect {
            op:
                op @ (EffectRenderOp::DisplacementMap { .. }
                | EffectRenderOp::Glass { .. }
                | EffectRenderOp::VectorBlur { .. }
                | EffectRenderOp::CameraLensBlur { .. }
                | EffectRenderOp::DepthBlur { .. }
                | EffectRenderOp::MultiIdMatte { .. }
                | crate::EffectRenderOp::DataMatte { .. }
                | EffectRenderOp::ChannelExtract { .. }
                | EffectRenderOp::AmbientOcclusion { .. }
                | EffectRenderOp::FieldDepth { .. }
                | EffectRenderOp::EnvironmentMap { .. }
                | EffectRenderOp::SurfaceMap { .. }
                | EffectRenderOp::LightingEffects { .. }),
            role: crate::AuxiliaryRole::Map,
            sampling,
            output_matte,
            ..
        } => {
            let (mapping, filter, out_of_bounds) = sampling.identity_codes();
            hasher.update([
                if *output_matte { 10 } else { 9 },
                effect_operation_shape_tag(op),
                mapping,
                filter,
                out_of_bounds,
            ]);
        }
        EffectGraphNodeKind::Source | EffectGraphNodeKind::CustomSource { .. } => {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "shape_identity_contains_source_dispatch",
                },
            );
        }
        EffectGraphNodeKind::ExternalInput { .. }
        | EffectGraphNodeKind::MultiSource { .. }
        | EffectGraphNodeKind::AuxiliaryEffect { .. } => {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "shape_identity_contains_auxiliary_input",
                },
            );
        }
    };
    Ok(())
}

pub(crate) const fn effect_operation_shape_tag(operation: &EffectRenderOp) -> u8 {
    operation.shape_tag()
}

/// Reusable exact CPU-DAG-prefix/GPU-DAG-suffix work prepared from one compiled graph.
/// A complete CPU graph has an upload-only suffix: its graph output becomes
/// complete only after the plan's real CPU-to-GPU transfer completes.
#[derive(Debug)]
pub struct PreparedHeterogeneousEffectWork {
    compiled: Arc<CompiledEffectGraph>,
    plan: Arc<CompiledEffectValueExecutionPlan>,
    cpu_nodes: Arc<[EffectGraphNodeId]>,
    cpu_dispatches: Arc<[PreparedCpuGraphDispatch]>,
    cpu_use_counts: Arc<HashMap<EffectMaterializationId, usize>>,
    cpu_input_materialization: EffectMaterializationId,
    transfers: Arc<[HeterogeneousCpuTransferEvidence]>,
    gpu_suffix: Arc<PreparedHeterogeneousGpuSuffix>,
    output_token: EffectCompletionToken,
    frame_extent: EffectFrameExtent,
    shape_identity: HeterogeneousEffectShapeIdentity,
    cpu_frontier_retained_bytes: u64,
    cpu_feedback_slots: usize,
    cpu_required_working_bytes: usize,
    cpu_pixel_reservations: Arc<[usize]>,
    mask_auxiliary_bytes: usize,
}

impl PreparedHeterogeneousEffectWork {
    /// Plan and prepare the currently executable CPU-F32→GPU-F32 graph route.
    ///
    /// This operation executes no pixels and performs no implicit fallback.
    pub fn prepare(
        compiled: Arc<CompiledEffectGraph>,
        environment: &EffectExecutionEnvironment,
        request: EffectGraphExecutionRequest,
    ) -> Result<Self, PreparedHeterogeneousEffectWorkError> {
        let plan = Arc::new(
            EffectGraphValuePlanner::new(&compiled, environment, request)?.build_cpu_to_gpu()?,
        );
        let input_lane = lane_by_id(environment, request.input_residency.lane).ok_or(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "input_lane_missing_after_planning",
            },
        )?;
        let output_lane = lane_by_id(environment, request.output_residency.lane).ok_or(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "output_lane_missing_after_planning",
            },
        )?;
        if input_lane.backend() != EffectProcessingBackend::Cpu
            || request.input_residency.format.precision != EffectWorkingPrecision::Float32
            || output_lane.backend() != EffectProcessingBackend::Gpu
            || request.output_residency.format.precision != EffectWorkingPrecision::Float32
        {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "endpoints_are_not_cpu_f32_to_gpu_f32",
                },
            );
        }

        let mut cpu_nodes = Vec::new();
        let mut cpu_dispatches = Vec::new();
        let mut gpu_nodes = Vec::new();
        let mut transfers = Vec::new();
        let mut entered_gpu = false;
        for step in plan.steps() {
            match step {
                EffectGraphExecutionStep::Release { .. } => {}
                EffectGraphExecutionStep::Dispatch {
                    node,
                    backend: EffectProcessingBackend::Cpu,
                    precision: EffectWorkingPrecision::Float32,
                    inputs,
                    output,
                    ..
                } if !entered_gpu => {
                    cpu_nodes.push(*node);
                    cpu_dispatches.push(PreparedCpuGraphDispatch {
                        output_format: plan
                            .materialization(*output)
                            .ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                                node: *node,
                            })?
                            .residency()
                            .format(),
                        node: *node,
                        inputs: Arc::clone(inputs),
                        output: *output,
                    });
                }
                EffectGraphExecutionStep::Transfer {
                    input,
                    output,
                    from,
                    to,
                    alpha_admission,
                    wait,
                    signal,
                    ..
                } if from.format.precision == EffectWorkingPrecision::Float32
                    && to.format.precision == EffectWorkingPrecision::Float32
                    && from.format.domain == to.format.domain
                    && to.format.exact_format().is_some()
                    && valid_alpha_transfer(*alpha_admission, *from, *to)
                    && lane_by_id(environment, from.lane)
                        .is_some_and(|lane| lane.backend() == EffectProcessingBackend::Cpu)
                    && lane_by_id(environment, to.lane)
                        .is_some_and(|lane| lane.backend() == EffectProcessingBackend::Gpu) =>
                {
                    transfers.push(HeterogeneousCpuTransferEvidence {
                        cpu_materialization: *input,
                        gpu_materialization: *output,
                        source_format: from.format,
                        alpha_admission: *alpha_admission,
                        format: to.format.exact_format().ok_or(
                            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                reason: "gpu_materialization_format_unresolved",
                            },
                        )?,
                        completed_cpu_token: *wait,
                        pending_gpu_input_token: *signal,
                    });
                }
                EffectGraphExecutionStep::Dispatch {
                    node,
                    backend: EffectProcessingBackend::Gpu,
                    precision: EffectWorkingPrecision::Float32,
                    ..
                } => {
                    entered_gpu = true;
                    gpu_nodes.push(*node);
                }
                _ => {
                    return Err(
                        PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                            reason: "route_contains_an_unexecutable_dispatch_or_transfer",
                        },
                    );
                }
            }
        }
        if cpu_nodes.is_empty() {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "route_requires_nonempty_cpu_prefix",
                },
            );
        }
        if transfers.is_empty() {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "route_requires_at_least_one_cpu_to_gpu_transfer",
                },
            );
        }
        let mut cpu_materializations = Vec::with_capacity(transfers.len());
        let mut gpu_materializations = Vec::with_capacity(transfers.len());
        let mut cpu_materialization_set = HashSet::with_capacity(transfers.len());
        let mut gpu_materialization_set = HashSet::with_capacity(transfers.len());
        for transfer in &transfers {
            let cpu_completion = plan.materialization(transfer.cpu_materialization).ok_or(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "cpu_materialization_missing",
                },
            )?;
            let gpu_input = plan.materialization(transfer.gpu_materialization).ok_or(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "gpu_input_materialization_missing",
                },
            )?;
            if cpu_completion.completion != transfer.completed_cpu_token
                || gpu_input.completion != transfer.pending_gpu_input_token
                || gpu_input.value != cpu_completion.value
                || cpu_completion.residency.format != transfer.source_format
                || gpu_input.residency.format.exact_format() != Some(transfer.format)
                || !cpu_materialization_set.insert(transfer.cpu_materialization)
                || !gpu_materialization_set.insert(transfer.gpu_materialization)
            {
                return Err(
                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                        reason: "cpu_to_gpu_completion_tokens_do_not_match",
                    },
                );
            }
            cpu_materializations.push(transfer.cpu_materialization);
            gpu_materializations.push(transfer.gpu_materialization);
        }
        validate_cpu_dag_gpu_tail_partition(
            &compiled,
            &plan,
            &cpu_dispatches,
            &cpu_materializations,
            &gpu_nodes,
        )?;
        let gpu_suffix = Arc::new(prepare_gpu_suffix(
            &compiled,
            &plan,
            &gpu_materializations,
            &gpu_nodes,
        )?);
        if gpu_suffix.input_materializations() != gpu_materializations {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "gpu_tail_does_not_consume_transferred_cpu_value",
                },
            );
        }
        let frame_extent = plan.frame_extent();
        let cpu_input_materialization = plan.input_materialization();
        let cpu_use_counts =
            cpu_materialization_use_counts(&cpu_dispatches, &cpu_materializations)?;
        let mask_auxiliary_bytes =
            PreparedMaskRasterSet::required_retained_bytes(compiled.graph())?
                .checked_add(PreparedMaskRasterSet::required_max_scratch_bytes(
                    compiled.graph(),
                )?)
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
        let (cpu_pixel_peak, mut cpu_pixel_reservations) = cpu_prefix_working_bytes(
            &compiled,
            &cpu_dispatches,
            &cpu_use_counts,
            cpu_input_materialization,
            &cpu_materializations,
            frame_extent,
        )?;
        for reservation in &mut cpu_pixel_reservations {
            *reservation = reservation
                .checked_add(mask_auxiliary_bytes)
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
        }
        let mut cpu_required_working_bytes = cpu_pixel_peak
            .checked_add(mask_auxiliary_bytes)
            .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
        for (dispatch, &pixels) in cpu_dispatches.iter().zip(&cpu_pixel_reservations) {
            let node = compiled.graph().node(dispatch.node).ok_or(
                PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: dispatch.node },
            )?;
            if let EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. } = &node.kind
            {
                let charge = crate::processor_residency::frame_processor_charge(
                    op,
                    frame_extent.width(),
                    frame_extent.height(),
                    std::num::NonZeroUsize::MIN,
                )?;
                cpu_required_working_bytes = cpu_required_working_bytes.max(
                    pixels
                        .checked_add(charge)
                        .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?,
                );
            }
        }
        let shape_identity =
            heterogeneous_effect_shape_identity(&compiled, &plan, &cpu_nodes, &gpu_nodes)?;
        let mut cpu_feedback_slots = 0usize;
        let mut cpu_feedback_bytes = crate::EffectProcessorFeedbackBatch::storage_bytes()
            .checked_mul(2)
            .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
        for dispatch in &cpu_dispatches {
            let Some(node) = compiled.graph().node(dispatch.node) else {
                return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                    node: dispatch.node,
                });
            };
            if let EffectGraphNodeKind::UnaryEffect {
                op: crate::EffectRenderOp::Custom { processor: Some(binding), .. },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: crate::EffectRenderOp::Custom { processor: Some(binding), .. },
                ..
            } = &node.kind
                && let Some(factory) = binding.float32_factory()
            {
                let bytes = factory.feedback_budget_bytes();
                if bytes != 0 {
                    cpu_feedback_slots += 1;
                    cpu_feedback_bytes = cpu_feedback_bytes
                        .checked_add(bytes)
                        .and_then(|total| {
                            total.checked_add(std::mem::size_of::<
                                crate::EffectProcessorFeedbackReceipt,
                            >())
                        })
                        .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
                }
            }
        }
        if cpu_feedback_slots > crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS {
            return Err(PreparedHeterogeneousEffectWorkError::CustomProcessor(
                crate::EffectExecutionError::ProcessorFeedbackCapacityExceeded {
                    limit: crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS,
                },
            ));
        }
        let cpu_required_working_bytes = cpu_required_working_bytes
            .checked_add(cpu_feedback_bytes)
            .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
        let cpu_frontier_retained_bytes = transfers.iter().try_fold(0_u64, |total, transfer| {
            let materialization = plan.materialization(transfer.cpu_materialization).ok_or(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "cpu_frontier_materialization_missing",
                },
            )?;
            total
                .checked_add(materialization.bytes())
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)
        })?;
        let cpu_frontier_retained_bytes = cpu_frontier_retained_bytes
            .checked_add(
                (cpu_feedback_bytes - crate::EffectProcessorFeedbackBatch::storage_bytes()) as u64,
            )
            .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
        let output_token = plan
            .materialization(plan.output_materialization())
            .ok_or(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "output_materialization_missing",
                },
            )?
            .completion;
        Ok(Self {
            compiled,
            plan,
            cpu_nodes: cpu_nodes.into(),
            cpu_dispatches: cpu_dispatches.into(),
            cpu_use_counts: Arc::new(cpu_use_counts),
            cpu_input_materialization,
            transfers: transfers.into(),
            gpu_suffix,
            output_token,
            frame_extent,
            shape_identity,
            cpu_frontier_retained_bytes,
            cpu_feedback_slots,
            cpu_required_working_bytes,
            cpu_pixel_reservations: cpu_pixel_reservations.into(),
            mask_auxiliary_bytes,
        })
    }

    /// Derived graph-value plan.
    pub fn plan(&self) -> &CompiledEffectValueExecutionPlan {
        &self.plan
    }

    /// Exact CPU prefix.
    pub fn cpu_nodes(&self) -> &[EffectGraphNodeId] {
        &self.cpu_nodes
    }

    /// A dispatch's output may be delivered directly to its GPU materialization
    /// only when that transfer is the unique use of the CPU value. CPU readers
    /// still require the exact CPU value, even if the same value also crosses to GPU.
    pub fn exclusive_gpu_transfer(
        &self,
        producer: EffectGraphNodeId,
    ) -> Option<HeterogeneousCpuTransferEvidence> {
        let output = self.cpu_dispatches.iter().find(|dispatch| dispatch.node == producer)?.output;
        if self.cpu_use_counts.get(&output) != Some(&1) {
            return None;
        }
        self.transfers
            .iter()
            .find(|transfer| transfer.cpu_materialization == output)
            .copied()
    }

    /// Whether this exact plan has a provider that can replace its CPU upload.
    pub fn has_device_frontier(&self) -> bool {
        self.device_frontier_count() != 0
    }

    /// Maximum native transfers that the prepared graph can produce.
    pub fn device_frontier_count(&self) -> usize {
        self.cpu_nodes
            .iter()
            .copied()
            .filter(|&producer| {
                self.exclusive_gpu_transfer(producer).is_some_and(|transfer| {
                    transfer.format().domain() == EffectColorDomain::SceneLinearRgb
                        && transfer.format().alpha()
                            == mondrian_core::ColorFrameAlpha::StraightCoverage
                        && self
                            .compiled
                            .graph()
                            .node(producer)
                            .is_some_and(node_supports_device_frontier)
                })
            })
            .count()
    }

    /// Bind one eligible producer to the renderer's actual device.
    pub fn gpu_frontier_request(
        &self,
        producer: EffectGraphNodeId,
        device: EffectGpuFrameDevice,
    ) -> Option<EffectGpuFrontierRequest> {
        let transfer = self.exclusive_gpu_transfer(producer)?;
        Some(EffectGpuFrontierRequest {
            graph: self.compiled.semantic_fingerprint(),
            producer,
            extent: self.frame_extent,
            transfer,
            device,
            max_retained_bytes: usize::MAX,
        })
    }

    /// Exact prepared GPU DAG suffix.
    pub fn gpu_suffix(&self) -> &PreparedHeterogeneousGpuSuffix {
        &self.gpu_suffix
    }

    /// Effects-owned executable route-shape identity.
    pub const fn shape_identity(&self) -> HeterogeneousEffectShapeIdentity {
        self.shape_identity
    }

    /// Pre-admitted feedback-bearing occurrences in this immutable CPU prefix.
    pub const fn cpu_feedback_slots(&self) -> usize {
        self.cpu_feedback_slots
    }

    /// Conservative logical bytes retained by successful CPU frontier values
    /// plus the exact provider-declared bounded feedback.
    ///
    /// This excludes the immutable caller input and transient CPU scratch;
    /// batch schedulers account those authorities separately.
    pub const fn cpu_frontier_retained_bytes(&self) -> u64 {
        self.cpu_frontier_retained_bytes
    }

    /// Peak controlled Float32 storage and processor charges for the CPU prefix.
    ///
    /// Includes graph values, kernel scratch, masks and the active processor's
    /// declared charge. Immutable caller input is accounted by its own owner.
    /// Schedulers must include this charge in attempt admission; execution
    /// repeats the check before allocating. Optional resident siblings yield
    /// to this cold-admitted work.
    pub const fn cpu_required_working_bytes(&self) -> usize {
        self.cpu_required_working_bytes
    }

    /// Execute only the prepared CPU prefix without cooperative cancellation.
    ///
    /// This wrapper is restricted to scalar references, tests, and explicitly
    /// uncancelled offline callers. Production Preview and Export must use
    /// [`Self::execute_cpu_prefix_with_checkpoint`].
    pub fn execute_cpu_prefix_uncancelled(
        &self,
        session: &mut EffectExecutionSession,
        generation: u64,
        input: crate::EffectFloatFrameView<'_>,
        frame_seed: i64,
        working_color_space: WorkingColorSpace,
    ) -> Result<PreparedHeterogeneousCpuCompletion, PreparedHeterogeneousEffectWorkError> {
        self.execute_cpu_prefix_with_checkpoint(
            session,
            generation,
            input,
            frame_seed,
            working_color_space,
            || None,
        )
    }

    /// Execute only the prepared CPU prefix with caller-owned cooperative
    /// cancellation/deadline checkpoints.
    ///
    /// The callback returns the exact stop reason selected by the owning
    /// execution attempt. It is invoked before allocation and at deterministic
    /// row/block boundaries in long-running scalar kernels. A stop discards the
    /// private partial buffer and never returns a CPU completion token.
    ///
    /// Success proves the CPU-frontier producer tokens. Upload and GPU-output
    /// tokens remain pending in the returned evidence. This Module never
    /// catches a suffix failure and reinterprets the complete graph on CPU.
    pub fn execute_cpu_prefix_with_checkpoint(
        &self,
        session: &mut EffectExecutionSession,
        generation: u64,
        input: crate::EffectFloatFrameView<'_>,
        frame_seed: i64,
        working_color_space: WorkingColorSpace,
        mut checkpoint: impl FnMut() -> Option<HeterogeneousCpuExecutionStopReason>,
    ) -> Result<PreparedHeterogeneousCpuCompletion, PreparedHeterogeneousEffectWorkError> {
        let mut poll = || {
            checkpoint().map(|reason| match reason {
                HeterogeneousCpuExecutionStopReason::Canceled => {
                    crate::EffectProcessorStopReason::Canceled
                }
                HeterogeneousCpuExecutionStopReason::DeadlineExpired => {
                    crate::EffectProcessorStopReason::DeadlineExpired
                }
            })
        };
        let mut control = crate::EffectProcessorControl::new(&mut poll);
        control.bind_observation(session.observation.clone());
        self.execute_cpu_prefix_with_control(
            session,
            generation,
            input,
            frame_seed,
            working_color_space,
            &mut control,
        )
    }

    /// Execute the complete CPU prefix with the caller's original Control.
    /// The caller binds observation/deadline and any invocation input service;
    /// this entry never replaces them. Existing feedback remains in Control;
    /// only new successful prefix facts move into the completion. Stop/failure
    /// publishes no completion or partial prefix feedback and never replays DSP.
    pub fn execute_cpu_prefix_with_control(
        &self,
        session: &mut EffectExecutionSession,
        generation: u64,
        input: crate::EffectFloatFrameView<'_>,
        frame_seed: i64,
        working_color_space: WorkingColorSpace,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<PreparedHeterogeneousCpuCompletion, PreparedHeterogeneousEffectWorkError> {
        let feedback_start = control.feedback_count();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            heterogeneous_processor_checkpoint(control, generation)?;
            let diagnostics = session.diagnostics();
            if diagnostics.generation != Some(generation) {
                return Err(
                    PreparedHeterogeneousEffectWorkError::SessionGenerationMismatch {
                        expected: generation,
                        observed: diagnostics.generation,
                    },
                );
            }
            let expected = usize::try_from(self.frame_extent.width())
                .ok()
                .and_then(|width| {
                    usize::try_from(self.frame_extent.height())
                        .ok()
                        .and_then(|height| width.checked_mul(height))
                })
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
            input.validate_controlled(&mut || {
                heterogeneous_processor_checkpoint(control, generation)
            })?;
            let declared = self
                .plan
                .materialization(self.cpu_input_materialization)
                .ok_or(
                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                        reason: "source_materialization_missing",
                    },
                )?
                .residency()
                .format();
            if input.extent() != self.frame_extent {
                return Err(crate::EffectFloatFrameError::ExtentMismatch {
                    expected,
                    actual: input.pixels().len(),
                }
                .into());
            }
            if declared.precision() != input.format().precision()
                || declared.domain() != input.format().domain()
            {
                return Err(crate::EffectFloatFrameError::FormatMismatch {
                    expected: EffectValueFormat::new(
                        declared.precision(),
                        declared.domain(),
                        input.format().alpha(),
                    ),
                    actual: input.format(),
                }
                .into());
            }
            if !declared.alpha().formats().contains(input.format().alpha()) {
                return Err(crate::EffectFloatFrameError::MaterializationAlpha {
                    admitted: declared.alpha().formats(),
                    actual: input.format().alpha(),
                }
                .into());
            }
            if input.pixels().len() != expected {
                return Err(PreparedHeterogeneousEffectWorkError::InputSizeMismatch {
                    expected,
                    actual: input.pixels().len(),
                });
            }
            // Cold route preparation may size immutable factories without a
            // sampling value. Actual CPU work admits its own dispatch subset before
            // sizing, retaining owners, or allocating any execution staging.
            if !input.extent().is_empty() {
                for dispatch in self.cpu_dispatches.iter() {
                    let node = self.compiled.graph().node(dispatch.node).ok_or(
                        PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                            node: dispatch.node,
                        },
                    )?;
                    if let EffectGraphNodeKind::UnaryEffect { op, .. }
                    | EffectGraphNodeKind::DomainEffect { op, .. } = &node.kind
                    {
                        crate::execution::admit_render_op_image_scale(op, input.sampling())?;
                    }
                }
            }
            let observation_bytes = control.observation_storage_bytes();
            let prior_feedback_owned =
                control.feedback_retained_bytes().saturating_sub(control.feedback_slot_bytes());
            if control.feedback_count().saturating_add(self.cpu_feedback_slots)
                > crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS
            {
                return Err(PreparedHeterogeneousEffectWorkError::CustomProcessor(
                    crate::EffectExecutionError::ProcessorFeedbackCapacityExceeded {
                        limit: crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS,
                    },
                ));
            }
            let observed_required = self
                .cpu_required_working_bytes
                .checked_add(observation_bytes)
                .and_then(|bytes| bytes.checked_add(prior_feedback_owned))
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
            if observed_required > diagnostics.max_working_bytes {
                return Err(
                    PreparedHeterogeneousEffectWorkError::WorkingBudgetExceeded {
                        required: observed_required,
                        limit: diagnostics.max_working_bytes,
                    },
                );
            }
            // Query immutable factory charges before masks, source copies or
            // native instances are allocated. Each node has its own pixel peak.
            for (dispatch, &pixels) in
                self.cpu_dispatches.iter().zip(self.cpu_pixel_reservations.iter())
            {
                heterogeneous_processor_checkpoint(control, generation)?;
                let node = self.compiled.graph().node(dispatch.node).ok_or(
                    PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: dispatch.node },
                )?;
                if let EffectGraphNodeKind::UnaryEffect { op, .. }
                | EffectGraphNodeKind::DomainEffect { op, .. } = &node.kind
                {
                    let charge = crate::processor_residency::frame_processor_charge(
                        op,
                        self.frame_extent.width(),
                        self.frame_extent.height(),
                        control.processor_parallelism(),
                    )?;
                    let required = pixels
                        .checked_add(observation_bytes)
                        .and_then(|bytes| bytes.checked_add(prior_feedback_owned))
                        .and_then(|bytes| bytes.checked_add(charge))
                        .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
                    if required > diagnostics.max_working_bytes {
                        return Err(
                            PreparedHeterogeneousEffectWorkError::WorkingBudgetExceeded {
                                required,
                                limit: diagnostics.max_working_bytes,
                            },
                        );
                    }
                }
            }
            let feedback_bytes = crate::EffectProcessorFeedbackBatch::storage_bytes()
                .checked_mul(2)
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
            let initial_bytes = expected
                .checked_mul(std::mem::size_of::<[f32; 4]>())
                .and_then(|bytes| bytes.checked_add(self.mask_auxiliary_bytes))
                .and_then(|bytes| bytes.checked_add(observation_bytes))
                .and_then(|bytes| bytes.checked_add(feedback_bytes))
                .and_then(|bytes| bytes.checked_add(prior_feedback_owned))
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
            session
                .processors
                .admit_working(diagnostics.max_working_bytes, initial_bytes)
                .map_err(
                    |refusal| PreparedHeterogeneousEffectWorkError::WorkingBudgetExceeded {
                        required: refusal.required_bytes,
                        limit: refusal.available_bytes,
                    },
                )?;
            heterogeneous_processor_checkpoint(control, generation)?;
            let prepared_masks = PreparedMaskRasterSet::prepare_controlled(
                self.compiled.graph(),
                self.frame_extent,
                &mut || heterogeneous_processor_checkpoint(control, generation),
            )
            .map_err(map_controlled_mask_error)?;
            let actual_mask_auxiliary_bytes = prepared_masks
                .retained_bytes()
                .checked_add(prepared_masks.max_scratch_bytes())
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
            if actual_mask_auxiliary_bytes > self.mask_auxiliary_bytes {
                return Err(
                    PreparedHeterogeneousEffectWorkError::MaskResourceContractMismatch {
                        planned: self.mask_auxiliary_bytes,
                        actual: actual_mask_auxiliary_bytes,
                    },
                );
            }
            heterogeneous_processor_checkpoint(control, generation)?;
            let (boundary_pixels, feedback) = execute_cpu_dag_prefix(
                session,
                self,
                input,
                frame_seed,
                &prepared_masks,
                generation,
                control,
            )?;
            let boundary_values = self
                .transfers
                .iter()
                .copied()
                .zip(boundary_pixels)
                .map(|(transfer, frame)| PreparedHeterogeneousCpuBoundaryValue { transfer, frame })
                .collect();
            Ok(PreparedHeterogeneousCpuCompletion {
                boundary_values,
                feedback,
                execution_plan: Arc::clone(&self.plan),
                gpu_suffix: Arc::clone(&self.gpu_suffix),
                evidence: HeterogeneousCpuCompletionEvidence {
                    graph_fingerprint: self.compiled.semantic_fingerprint(),
                    generation,
                    frame_extent: self.frame_extent,
                    sampling: input.sampling(),
                    frame_seed,
                    working_color_space,
                    completed_cpu_nodes: Arc::clone(&self.cpu_nodes),
                    transfers: Arc::clone(&self.transfers),
                    pending_output_token: self.output_token,
                },
            })
        }));
        match result {
            Ok(Ok(completion)) => Ok(completion),
            Ok(Err(error)) => {
                let _ = control.take_feedback_since(feedback_start);
                Err(error)
            }
            Err(payload) => {
                let _ = control.take_feedback_since(feedback_start);
                std::panic::resume_unwind(payload)
            }
        }
    }
}

fn map_controlled_mask_error(
    error: ControlledMaskRasterError<PreparedHeterogeneousEffectWorkError>,
) -> PreparedHeterogeneousEffectWorkError {
    match error {
        ControlledMaskRasterError::Raster(error) => error.into(),
        ControlledMaskRasterError::Checkpoint(error) => error,
    }
}

#[allow(clippy::too_many_arguments)]
fn heterogeneous_processor_checkpoint(
    control: &mut crate::EffectProcessorControl<'_>,
    generation: u64,
) -> Result<(), PreparedHeterogeneousEffectWorkError> {
    control
        .check()
        .map_err(|_| PreparedHeterogeneousEffectWorkError::ExecutionStopped {
            generation,
            reason: match control.stop_reason() {
                Some(crate::EffectProcessorStopReason::DeadlineExpired) => {
                    HeterogeneousCpuExecutionStopReason::DeadlineExpired
                }
                _ => HeterogeneousCpuExecutionStopReason::Canceled,
            },
        })
}

fn execute_cpu_dag_prefix(
    session: &mut EffectExecutionSession,
    work: &PreparedHeterogeneousEffectWork,
    input: crate::EffectFloatFrameView<'_>,
    frame_seed: i64,
    prepared_masks: &PreparedMaskRasterSet,
    generation: u64,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<
    (
        Vec<HeterogeneousFrontierFrame>,
        crate::EffectProcessorFeedbackBatch,
    ),
    PreparedHeterogeneousEffectWorkError,
> {
    let compiled = &work.compiled;
    let dispatches = &work.cpu_dispatches;
    let extent = work.frame_extent;
    let mut delivered = HashMap::new();
    let mut delivered_bytes = 0usize;
    let mut delivered_native_bytes = 0usize;
    let feedback_start = control.feedback_count();
    let mut feedback = crate::EffectProcessorFeedbackBatch::new();
    let mut outputs = HashMap::with_capacity(dispatches.len().saturating_add(1));
    outputs.insert(
        work.cpu_input_materialization,
        copy_cpu_pixels_controlled(input, &mut || {
            heterogeneous_processor_checkpoint(control, generation)
        })?,
    );
    let mut remaining = (*work.cpu_use_counts).clone();
    heterogeneous_processor_checkpoint(control, generation)?;

    for (dispatch, &pixels) in dispatches.iter().zip(work.cpu_pixel_reservations.iter()) {
        heterogeneous_processor_checkpoint(control, generation)?;
        let feedback_bytes = feedback
            .retained_bytes()
            .checked_add(crate::EffectProcessorFeedbackBatch::storage_bytes())
            .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
        let occupied = pixels
            .checked_add(delivered_bytes)
            .and_then(|bytes| bytes.checked_add(feedback_bytes))
            .and_then(|bytes| bytes.checked_add(control.observation_storage_bytes()))
            .and_then(|bytes| {
                bytes.checked_add(
                    control.feedback_retained_bytes().saturating_sub(control.feedback_slot_bytes()),
                )
            })
            .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
        session
            .processors
            .admit_working(session.max_working_bytes(), occupied)
            .map_err(
                |refusal| PreparedHeterogeneousEffectWorkError::WorkingBudgetExceeded {
                    required: refusal.required_bytes,
                    limit: refusal.available_bytes,
                },
            )?;
        let node = compiled.graph().node(dispatch.node).cloned().ok_or(
            PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: dispatch.node },
        )?;
        let mut inputs = dispatch
            .inputs
            .iter()
            .copied()
            .map(|materialization| {
                take_cpu_materialization(
                    &mut outputs,
                    &mut remaining,
                    materialization,
                    dispatch.node,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;

        let output = match node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::AdvancedLightning { grade },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::AdvancedLightning { grade },
                ..
            } => {
                let source = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let result = crate::advanced_lightning::apply_advanced_lightning_controlled(
                    source, extent, *grade, control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::AdvancedLightning)?
            }
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Paint { grade }, .. }
            | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Paint { grade }, .. } => {
                let primary = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let result = crate::paint::execute_paint_node(primary, extent, &grade, control);
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::Paint)?
            }
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Liquify { grade }, .. }
            | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Liquify { grade }, .. } => {
                let primary = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let result = crate::liquify::execute_liquify_node(primary, extent, &grade, control);
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::Liquify)?
            }
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::DeadPixelFixer { grade },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::DeadPixelFixer { grade },
                ..
            } => {
                let primary = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let result = crate::dead_pixel_fixer::execute_dead_pixel_node(
                    primary, extent, &grade, control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::DeadPixelFixer)?
            }
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::FilmDamage { grade }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::FilmDamage { grade }, ..
            } => {
                let primary = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let result = crate::film_damage::apply_film_damage_controlled(
                    primary, extent, *grade, control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::FilmDamage)?
            }
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::CameraLensBlur { grade },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::CameraLensBlur { grade },
                ..
            } => {
                let primary = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let result = crate::camera_lens_blur::execute_lens_blur_node(
                    primary, extent, None, *grade, control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::CameraLensBlur)?
            }
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::EnvironmentMap { grade },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::EnvironmentMap { grade },
                ..
            } => {
                let primary = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let result = crate::environment_map::apply_environment_map_controlled(
                    primary, extent, None, *grade, control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::EnvironmentMap)?
            }
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::SurfaceMap { grade }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::SurfaceMap { grade }, ..
            } => {
                let primary = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let result = crate::surface_map::apply_surface_map_controlled(
                    primary, extent, None, *grade, control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::SurfaceMap)?
            }
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::LightingEffects { grade },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::LightingEffects { grade },
                ..
            } => {
                let primary = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let result = crate::lighting_effects::apply_lighting_effects_controlled(
                    primary, extent, None, *grade, control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::LightingEffects)?
            }
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::VectorBlur { grade }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::VectorBlur { grade }, ..
            } => {
                let primary = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let result = crate::vector_blur::execute_vector_blur_node(
                    primary, extent, None, grade, control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::VectorBlur)?
            }
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::Glass { grade, lighting, projection },
                ..
            } => {
                let primary = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let result = crate::glass::execute_glass_node(
                    primary,
                    grade,
                    lighting.as_deref(),
                    projection,
                    extent,
                    None,
                    dispatch.node,
                    control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::Glass)?
            }
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. } => {
                let mut output = take_single_cpu_input(&mut inputs, dispatch.node)?;
                let supported = if matches!(op, crate::EffectRenderOp::Custom { .. }) {
                    let caller_owned_bytes = outputs
                        .values()
                        .chain(inputs.iter())
                        .chain(std::iter::once(&output))
                        .fold(delivered_bytes, |bytes, frame| {
                            bytes.saturating_add(frame.retained_bytes())
                        });
                    if feedback.len().saturating_add(control.feedback_count())
                        >= crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS
                        && matches!(&op, crate::EffectRenderOp::Custom { processor: Some(binding), .. } if binding.float32_factory().is_some_and(|factory| factory.feedback_budget_bytes() != 0))
                    {
                        // Refuse before DSP; do not replay an advanced provider.
                        return Err(PreparedHeterogeneousEffectWorkError::CustomProcessor(
                            crate::EffectExecutionError::ProcessorFeedbackCapacityExceeded {
                                limit: crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS,
                            },
                        ));
                    }
                    if let Some(target) = control
                        .gpu_frontier_admission()
                        .and_then(|(device, bytes)| {
                            let remaining = bytes.checked_sub(delivered_native_bytes)?;
                            if remaining == 0 {
                                return None;
                            }
                            work.gpu_frontier_request(dispatch.node, device)
                                .map(|request| request.with_max_retained_bytes(remaining))
                        })
                        .filter(|target| {
                            target.transfer().format().domain() == EffectColorDomain::SceneLinearRgb
                                && target.transfer().format().alpha()
                                    == mondrian_core::ColorFrameAlpha::StraightCoverage
                        })
                        && op_supports_device_frontier(&op)
                    {
                        let held = caller_owned_bytes
                            .saturating_add(prepared_masks.retained_bytes())
                            .saturating_add(
                                feedback_bytes.saturating_sub(control.feedback_slot_bytes()),
                            )
                            .saturating_add(control.observation_storage_bytes());
                        let format = output.format();
                        let sampling = output.sampling();
                        let delivery = session
                            .processor_execution()
                            .invoke_image(
                                compiled,
                                dispatch.node,
                                Some(crate::EffectFloatImageInput::Viewport(&output)),
                                extent,
                                format,
                                sampling,
                                frame_seed,
                                Some(crate::EffectProcessorInputRegion::FullFrame),
                                Some(target),
                                held,
                                control,
                            )
                            .map_err(PreparedHeterogeneousEffectWorkError::CustomProcessor)?
                            .0
                            .into_frontier();
                        heterogeneous_processor_checkpoint(control, generation)?;
                        let delivery = match delivery {
                            EffectGpuFrontierOutput::Device(frame) => {
                                delivered_native_bytes += frame.retained_bytes();
                                HeterogeneousFrontierFrame::Device(frame)
                            }
                            EffectGpuFrontierOutput::Cpu(
                                crate::EffectFloatImageOutput::Complete(image),
                            ) => HeterogeneousFrontierFrame::Cpu(place_frontier_file_output(
                                output,
                                image,
                                target.transfer(),
                                control,
                                generation,
                            )?),
                            EffectGpuFrontierOutput::Cpu(
                                crate::EffectFloatImageOutput::Region(_),
                            ) => {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                                        node: dispatch.node,
                                    },
                                )
                            }
                        };
                        append_prefix_feedback(&mut feedback, control, feedback_start)?;
                        delivered_bytes = delivered_bytes
                            .checked_add(delivery.retained_bytes())
                            .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
                        delivered.insert(dispatch.output, delivery);
                        continue;
                    }
                    let input_stage = control.input_stage_for(compiled, dispatch.node);
                    let result = control.with_input_stage(input_stage, |control| {
                        apply_custom_render_op_f32(
                            &mut output,
                            &op,
                            frame_seed,
                            Some(session),
                            // The existing two feedback-slot reservations already
                            // include this Control's Vec. The scalar adapter
                            // charges that Vec and caller-owned receipts itself.
                            caller_owned_bytes
                                .saturating_add(prepared_masks.retained_bytes())
                                .saturating_add(
                                    feedback_bytes.saturating_sub(control.feedback_slot_bytes()),
                                )
                                .saturating_add(control.observation_storage_bytes()),
                            control,
                        )
                    });
                    heterogeneous_processor_checkpoint(control, generation)?;
                    result?;
                    append_prefix_feedback(&mut feedback, control, feedback_start)?;
                    true
                } else {
                    output = crate::materialize_finite_coverage_controlled(
                        output,
                        crate::EffectAlphaConsumer::StraightCoverageOperation,
                        &mut || heterogeneous_processor_checkpoint(control, generation),
                    )?;
                    let sampling = output.sampling();
                    apply_render_op_f32_controlled(
                        output.allocation_mut(),
                        extent.width(),
                        extent.height(),
                        sampling,
                        &op,
                        frame_seed,
                        &mut || heterogeneous_processor_checkpoint(control, generation),
                    )?
                };
                if !supported {
                    return Err(
                        PreparedHeterogeneousEffectWorkError::UnsupportedCpuOperation {
                            node: dispatch.node,
                        },
                    );
                }
                output
            }
            EffectGraphNodeKind::Blend { blend_mode, opacity, .. } => {
                if inputs.len() != 2 {
                    return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    });
                }
                let overlay =
                    inputs.pop().ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                let mut base =
                    inputs.pop().ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                crate::blend_float_frames_controlled(
                    &mut base,
                    overlay.view(),
                    opacity,
                    blend_mode,
                    frame_seed,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )?;
                base
            }
            EffectGraphNodeKind::Mask { invert, mask_op, .. } => {
                if inputs.len() != 2 {
                    return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    });
                }
                let mask =
                    inputs.pop().ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                let output =
                    inputs.pop().ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                if output.len() != mask.len() {
                    return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    });
                }
                let mut output = crate::materialize_finite_coverage_controlled(
                    output,
                    crate::EffectAlphaConsumer::AlphaMask,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )?;
                let mask = crate::materialize_finite_coverage_controlled(
                    mask,
                    crate::EffectAlphaConsumer::AlphaMask,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )?;
                output.ensure_same_grid(mask.view())?;
                apply_alpha_mask_f32_region_controlled(
                    &mut output,
                    &mask,
                    invert,
                    mask_op,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )?;
                output
            }
            EffectGraphNodeKind::MaskCombine { mask_op, .. } => {
                if inputs.len() != 2 {
                    return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    });
                }
                let right =
                    inputs.pop().ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                let left =
                    inputs.pop().ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                if left.len() != right.len() {
                    return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    });
                }
                let mut left = crate::materialize_finite_coverage_controlled(
                    left,
                    crate::EffectAlphaConsumer::AlphaMask,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )?;
                let right = crate::materialize_finite_coverage_controlled(
                    right,
                    crate::EffectAlphaConsumer::AlphaMask,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )?;
                left.ensure_same_grid(right.view())?;
                combine_alpha_masks_f32_controlled(&mut left, &right, mask_op, &mut || {
                    heterogeneous_processor_checkpoint(control, generation)
                })?;
                left
            }
            EffectGraphNodeKind::MatteMix { amount, .. } => {
                if inputs.len() != 3 {
                    return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    });
                }
                let matte =
                    inputs.pop().ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                let graded =
                    inputs.pop().ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                let base =
                    inputs.pop().ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                if base.len() != graded.len() || base.len() != matte.len() {
                    return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    });
                }
                let mut base = crate::materialize_finite_coverage_controlled(
                    base,
                    crate::EffectAlphaConsumer::AlphaMask,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )?;
                let graded = crate::materialize_finite_coverage_controlled(
                    graded,
                    crate::EffectAlphaConsumer::AlphaMask,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )?;
                let matte = crate::materialize_finite_coverage_controlled(
                    matte,
                    crate::EffectAlphaConsumer::AlphaMask,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )?;
                base.ensure_same_grid(graded.view())?;
                base.ensure_same_grid(matte.view())?;
                matte_mix_f32_controlled(&mut base, &graded, &matte, amount, &mut || {
                    heterogeneous_processor_checkpoint(control, generation)
                })?;
                base
            }
            EffectGraphNodeKind::PreviewWindow { window, .. } => {
                let invalid =
                    PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: dispatch.node };
                let [original, processed] = <[_; 2]>::try_from(inputs).map_err(|_| invalid)?;
                let mut checkpoint = || heterogeneous_processor_checkpoint(control, generation);
                let mut original = crate::materialize_finite_coverage_controlled(
                    original,
                    crate::EffectAlphaConsumer::AlphaMask,
                    &mut checkpoint,
                )?;
                let processed = crate::materialize_finite_coverage_controlled(
                    processed,
                    crate::EffectAlphaConsumer::AlphaMask,
                    &mut checkpoint,
                )?;
                original.ensure_same_grid(processed.view())?;
                let region = original.extent().full_frame_roi();
                let sampling = original.sampling();
                window.apply(&mut original, &processed, region, sampling, &mut checkpoint)?;
                original
            }
            EffectGraphNodeKind::GrainSampleBoxes { placement, .. } => {
                let invalid = || PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                    node: dispatch.node,
                };
                let boxes = placement.boxes().ok_or_else(invalid)?;
                let [input] = <[_; 1]>::try_from(inputs).map_err(|_| invalid())?;
                if input.extent() != boxes.extent() {
                    return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    });
                }
                let mut checkpoint = || heterogeneous_processor_checkpoint(control, generation);
                let mut frame = crate::materialize_finite_coverage_controlled(
                    input,
                    crate::EffectAlphaConsumer::AlphaMask,
                    &mut checkpoint,
                )?;
                let roi = frame.extent().full_frame_roi();
                boxes.apply(&mut frame, roi, &mut checkpoint)?;
                frame
            }
            EffectGraphNodeKind::MultiInput { blend_mode, opacity, .. } => {
                if inputs.is_empty() {
                    return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    });
                }
                let mut inputs = inputs.into_iter();
                let mut output = inputs.next().ok_or(
                    PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: dispatch.node },
                )?;
                for overlay in inputs {
                    crate::blend_float_frames_controlled(
                        &mut output,
                        overlay.view(),
                        opacity,
                        blend_mode,
                        frame_seed,
                        &mut || heterogeneous_processor_checkpoint(control, generation),
                    )?;
                }
                output
            }
            EffectGraphNodeKind::MaskSource { invert, .. } => {
                if !inputs.is_empty() {
                    return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    });
                }
                let raster = prepared_masks.get(dispatch.node).ok_or(
                    PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: dispatch.node },
                )?;
                let mut output = raster
                    .rasterize_rgba_f32_controlled(extent.full_frame_roi(), &mut || {
                        heterogeneous_processor_checkpoint(control, generation)
                    })
                    .map_err(map_controlled_mask_error)?;
                if invert {
                    invert_alpha_mask_f32_in_place(&mut output);
                }
                crate::EffectFloatFrame::from_pixels(
                    extent,
                    EffectValueFormat::new(
                        EffectWorkingPrecision::Float32,
                        EffectColorDomain::AlphaMask,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    input.sampling(),
                    output,
                )?
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                op:
                    EffectRenderOp::CameraLensBlur { grade }
                    | EffectRenderOp::DepthBlur { grade: crate::DepthBlurGrade(grade) },
                role: crate::AuxiliaryRole::Map,
                sampling,
                ..
            } => {
                let [primary, auxiliary]: [crate::EffectFloatFrame; 2] = inputs
                    .try_into()
                    .map_err(|_| PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                let raster = crate::AuxiliaryFloatFrame::new(
                    auxiliary.view(),
                    crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
                );
                let result = crate::camera_lens_blur::execute_lens_blur_node(
                    primary,
                    extent,
                    Some((raster, sampling)),
                    *grade,
                    control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::CameraLensBlur)?
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                op: EffectRenderOp::EnvironmentMap { grade },
                role: crate::AuxiliaryRole::Map,
                sampling,
                ..
            } => {
                let [primary, auxiliary]: [crate::EffectFloatFrame; 2] = inputs
                    .try_into()
                    .map_err(|_| PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                let raster = crate::AuxiliaryFloatFrame::new(
                    auxiliary.view(),
                    crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
                );
                let result = crate::environment_map::apply_environment_map_controlled(
                    primary,
                    extent,
                    Some((raster, sampling)),
                    *grade,
                    control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::EnvironmentMap)?
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                op: EffectRenderOp::SurfaceMap { grade },
                role: crate::AuxiliaryRole::Map,
                sampling,
                ..
            } => {
                let [primary, auxiliary]: [crate::EffectFloatFrame; 2] = inputs
                    .try_into()
                    .map_err(|_| PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                let raster = crate::AuxiliaryFloatFrame::new(
                    auxiliary.view(),
                    crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
                );
                let result = crate::surface_map::apply_surface_map_controlled(
                    primary,
                    extent,
                    Some((raster, sampling)),
                    *grade,
                    control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::SurfaceMap)?
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                op: EffectRenderOp::LightingEffects { grade },
                role: crate::AuxiliaryRole::Map,
                sampling,
                ..
            } => {
                let [primary, auxiliary]: [crate::EffectFloatFrame; 2] = inputs
                    .try_into()
                    .map_err(|_| PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                let raster = crate::AuxiliaryFloatFrame::new(
                    auxiliary.view(),
                    crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
                );
                let result = crate::lighting_effects::apply_lighting_effects_controlled(
                    primary,
                    extent,
                    Some((raster, sampling)),
                    *grade,
                    control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::LightingEffects)?
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                op: EffectRenderOp::VectorBlur { grade },
                role: crate::AuxiliaryRole::Map,
                sampling,
                ..
            } => {
                let [primary, auxiliary]: [crate::EffectFloatFrame; 2] = inputs
                    .try_into()
                    .map_err(|_| PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                let raster = crate::AuxiliaryFloatFrame::new(
                    auxiliary.view(),
                    crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
                );
                let result = crate::vector_blur::execute_vector_blur_node(
                    primary,
                    extent,
                    Some((raster, sampling)),
                    grade,
                    control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::VectorBlur)?
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                op: EffectRenderOp::Glass { grade, lighting, projection },
                role: crate::AuxiliaryRole::Map,
                sampling,
                ..
            } => {
                let [primary, auxiliary]: [crate::EffectFloatFrame; 2] = inputs
                    .try_into()
                    .map_err(|_| PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                let raster = crate::AuxiliaryFloatFrame::new(
                    auxiliary.view(),
                    crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
                );
                let result = crate::glass::execute_glass_node(
                    primary,
                    grade,
                    lighting.as_deref(),
                    projection,
                    extent,
                    Some((raster, sampling)),
                    dispatch.node,
                    control,
                );
                heterogeneous_processor_checkpoint(control, generation)?;
                result.map_err(PreparedHeterogeneousEffectWorkError::Glass)?
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                op: op @ EffectRenderOp::Fill { .. },
                role: crate::AuxiliaryRole::Matte,
                sampling,
                output_matte,
                ..
            }
            | EffectGraphNodeKind::AuxiliaryEffect {
                op:
                    op @ (EffectRenderOp::ChannelCombiner { .. }
                    | EffectRenderOp::SetMatte { .. }
                    | EffectRenderOp::DifferenceMatte { .. }
                    | EffectRenderOp::Blend { .. }
                    | EffectRenderOp::CompoundArithmetic { .. }),
                role: crate::AuxiliaryRole::Layer,
                sampling,
                output_matte,
                ..
            }
            | EffectGraphNodeKind::AuxiliaryEffect {
                op:
                    op @ (EffectRenderOp::DisplacementMap { .. }
                    | EffectRenderOp::CompoundBlur { .. }
                    | EffectRenderOp::MultiIdMatte { .. }
                    | crate::EffectRenderOp::DataMatte { .. }
                    | EffectRenderOp::ChannelExtract { .. }
                    | EffectRenderOp::AmbientOcclusion { .. }
                    | EffectRenderOp::FieldDepth { .. }
                    | EffectRenderOp::Texturize { .. }),
                role: crate::AuxiliaryRole::Map,
                sampling,
                output_matte,
                ..
            } => {
                let [primary, auxiliary]: [crate::EffectFloatFrame; 2] = inputs
                    .try_into()
                    .map_err(|_| PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                        node: dispatch.node,
                    })?;
                if !output_matte {
                    primary.ensure_same_grid(auxiliary.view())?;
                }
                let mut primary = crate::materialize_finite_coverage_controlled(
                    primary,
                    crate::EffectAlphaConsumer::StraightCoverageOperation,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )?;
                let raster = crate::AuxiliaryFloatFrame::new(
                    auxiliary.view(),
                    crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
                );
                let mut checkpoint = || heterogeneous_processor_checkpoint(control, generation);
                let supported = if output_matte && let EffectRenderOp::SetMatte { grade } = op {
                    let width = extent.width();
                    let height = extent.height();
                    let produced = crate::set_matte::apply_set_matte_auxiliary_region_controlled(
                        primary.allocation_mut(),
                        crate::adjustment::EffectRasterRegion::new(
                            width, height, 0, 0, width, height,
                        ),
                        raster,
                        grade,
                        sampling,
                        true,
                        &mut checkpoint,
                    )?;
                    primary.set_format_after_write(
                        primary.format().with_domain(EffectColorDomain::AlphaMask),
                    );
                    produced
                } else {
                    crate::auxiliary::apply_auxiliary_effect_f32(
                        primary.allocation_mut(),
                        extent.width(),
                        extent.height(),
                        &op,
                        raster,
                        sampling,
                        &mut checkpoint,
                    )?
                };
                if !supported {
                    return Err(
                        PreparedHeterogeneousEffectWorkError::UnsupportedCpuOperation {
                            node: dispatch.node,
                        },
                    );
                }
                primary
            }
            EffectGraphNodeKind::Source
            | EffectGraphNodeKind::CustomSource { .. }
            | EffectGraphNodeKind::ExternalInput { .. }
            | EffectGraphNodeKind::MultiSource { .. }
            | EffectGraphNodeKind::AuxiliaryEffect { .. } => {
                return Err(
                    PreparedHeterogeneousEffectWorkError::UnsupportedCpuOperation {
                        node: dispatch.node,
                    },
                );
            }
        };
        output.validate()?;
        if !dispatch.output_format.admits(output.format()) {
            return Err(crate::EffectFloatFrameError::MaterializationAlpha {
                admitted: dispatch.output_format.alpha().formats(),
                actual: output.alpha(),
            }
            .into());
        }
        if outputs.insert(dispatch.output, output).is_some() {
            return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                node: dispatch.node,
            });
        }
    }
    heterogeneous_processor_checkpoint(control, generation)?;
    let output_node = dispatches.last().map(|dispatch| dispatch.node).ok_or(
        PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
            reason: "cpu_dag_has_no_dispatch",
        },
    )?;
    let mut boundary_values = Vec::with_capacity(work.transfers.len());
    for transfer in work.transfers.iter() {
        let output = &transfer.cpu_materialization;
        let remaining_uses = remaining
            .get_mut(output)
            .ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: output_node })?;
        if *remaining_uses != 1 {
            return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                node: output_node,
            });
        }
        *remaining_uses = 0;
        if let Some(frame) = delivered.remove(output) {
            boundary_values.push(frame);
            continue;
        }
        let frame = outputs
            .remove(output)
            .ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: output_node })?;
        if !transfer.source_format.admits(frame.format()) {
            return Err(crate::EffectFloatFrameError::MaterializationAlpha {
                admitted: transfer.source_format.alpha().formats(),
                actual: frame.alpha(),
            }
            .into());
        }
        let frame = match transfer.alpha_admission {
            EffectAlphaMaterializationAdmission::Preserve => frame,
            EffectAlphaMaterializationAdmission::FiniteStraightCoverage => {
                crate::materialize_finite_coverage_controlled(
                    frame,
                    crate::EffectAlphaConsumer::HeterogeneousRoute,
                    &mut || heterogeneous_processor_checkpoint(control, generation),
                )?
            }
        };
        if frame.format() != transfer.format {
            return Err(crate::EffectFloatFrameError::FormatMismatch {
                expected: transfer.format,
                actual: frame.format(),
            }
            .into());
        }
        boundary_values.push(HeterogeneousFrontierFrame::Cpu(frame));
    }
    if !outputs.is_empty()
        || !delivered.is_empty()
        || remaining.values().any(|remaining| *remaining != 0)
    {
        return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: output_node });
    }
    Ok((boundary_values, feedback))
}

fn op_supports_device_frontier(op: &crate::EffectRenderOp) -> bool {
    matches!(op, crate::EffectRenderOp::Custom { processor: Some(binding), .. }
        if binding.float32_factory().is_some_and(|factory| factory.supports_gpu_frontier()))
}

fn node_supports_device_frontier(node: &crate::EffectGraphNode) -> bool {
    match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op, .. }
        | EffectGraphNodeKind::DomainEffect { op, .. } => op_supports_device_frontier(op),
        _ => false,
    }
}

fn append_prefix_feedback(
    feedback: &mut crate::EffectProcessorFeedbackBatch,
    control: &mut crate::EffectProcessorControl<'_>,
    start: usize,
) -> Result<(), PreparedHeterogeneousEffectWorkError> {
    let overflow = |_| {
        PreparedHeterogeneousEffectWorkError::CustomProcessor(
            crate::EffectExecutionError::ProcessorFeedbackCapacityExceeded {
                limit: crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS,
            },
        )
    };
    let newly_completed = control.take_feedback_since(start).map_err(overflow)?;
    feedback.append(newly_completed).map_err(overflow)
}

/// Preserve complete-image placement on the fixed graph raster when native
/// target negotiation selected the file. Reuse the original input allocation.
fn place_frontier_file_output(
    mut viewport: crate::EffectFloatFrame,
    image: crate::EffectFloatImage,
    transfer: HeterogeneousCpuTransferEvidence,
    control: &mut crate::EffectProcessorControl<'_>,
    generation: u64,
) -> Result<crate::EffectFloatFrame, PreparedHeterogeneousEffectWorkError> {
    let mut checkpoint = || heterogeneous_processor_checkpoint(control, generation);
    let layout = image.layout();
    viewport.ensure_same_sampling(layout.sampling())?;
    if !transfer.source_format.admits(layout.format()) {
        return Err(crate::EffectFloatFrameError::FormatMismatch {
            expected: transfer.format(),
            actual: layout.format(),
        }
        .into());
    }
    let rendered = if let Some((frame, origin)) = image.into_image() {
        let frame = match transfer.alpha_admission {
            EffectAlphaMaterializationAdmission::Preserve => frame,
            EffectAlphaMaterializationAdmission::FiniteStraightCoverage => {
                crate::materialize_finite_coverage_controlled(
                    frame,
                    crate::EffectAlphaConsumer::HeterogeneousRoute,
                    &mut checkpoint,
                )?
            }
        };
        if frame.format() != transfer.format() {
            return Err(crate::EffectFloatFrameError::FormatMismatch {
                expected: transfer.format(),
                actual: frame.format(),
            }
            .into());
        }
        if origin == [0, 0] && frame.extent() == viewport.extent() {
            return Ok(frame);
        }
        Some((frame, origin))
    } else {
        None
    };
    let width = viewport.width() as usize;
    let height = viewport.height() as usize;
    for block in viewport.allocation_mut().chunks_mut(4096) {
        checkpoint()?;
        block.fill([0.0; 4]);
    }
    if let Some((source, [x, y])) = rendered {
        let [x, y] = [i64::from(x), i64::from(y)];
        let x0 = x.max(0);
        let x1 = (x + i64::from(source.width())).min(width as i64);
        let y0 = y.max(0);
        let y1 = (y + i64::from(source.height())).min(height as i64);
        if x0 < x1 && y0 < y1 {
            for row in y0..y1 {
                let first = (row - y) as usize * source.width() as usize + (x0 - x) as usize;
                let dest = row as usize * width + x0 as usize;
                let count = (x1 - x0) as usize;
                for (from, to) in source.pixels()[first..first + count]
                    .chunks(4096)
                    .zip(viewport.allocation_mut()[dest..dest + count].chunks_mut(4096))
                {
                    checkpoint()?;
                    to.copy_from_slice(from);
                }
            }
        }
    }
    viewport.set_format_after_write(transfer.format());
    checkpoint()?;
    Ok(viewport)
}

fn take_single_cpu_input(
    inputs: &mut Vec<crate::EffectFloatFrame>,
    node: EffectGraphNodeId,
) -> Result<crate::EffectFloatFrame, PreparedHeterogeneousEffectWorkError> {
    if inputs.len() != 1 {
        return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node });
    }
    inputs
        .pop()
        .ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node })
}

fn take_cpu_materialization(
    outputs: &mut HashMap<EffectMaterializationId, crate::EffectFloatFrame>,
    remaining: &mut HashMap<EffectMaterializationId, usize>,
    materialization: EffectMaterializationId,
    node: EffectGraphNodeId,
    checkpoint: &mut impl FnMut() -> Result<(), PreparedHeterogeneousEffectWorkError>,
) -> Result<crate::EffectFloatFrame, PreparedHeterogeneousEffectWorkError> {
    let remaining_uses = remaining
        .get_mut(&materialization)
        .ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node })?;
    if *remaining_uses == 0 {
        return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node });
    }
    *remaining_uses -= 1;
    if *remaining_uses == 0 {
        outputs
            .remove(&materialization)
            .ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node })
    } else {
        let pixels = outputs
            .get(&materialization)
            .ok_or(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node })?;
        copy_cpu_pixels_controlled(pixels.view(), checkpoint)
    }
}

fn copy_cpu_pixels_controlled(
    source: crate::EffectFloatFrameView<'_>,
    checkpoint: &mut impl FnMut() -> Result<(), PreparedHeterogeneousEffectWorkError>,
) -> Result<crate::EffectFloatFrame, PreparedHeterogeneousEffectWorkError> {
    let mut copy = Vec::with_capacity(source.pixels().len());
    for chunk in source.pixels().chunks(4096) {
        checkpoint()?;
        copy.extend_from_slice(chunk);
    }
    checkpoint()?;
    Ok(crate::EffectFloatFrame::from_pixels(
        source.extent(),
        source.format(),
        source.sampling(),
        copy,
    )?)
}

fn cpu_prefix_working_bytes(
    compiled: &CompiledEffectGraph,
    dispatches: &[PreparedCpuGraphDispatch],
    use_counts: &HashMap<EffectMaterializationId, usize>,
    input_materialization: EffectMaterializationId,
    output_materializations: &[EffectMaterializationId],
    extent: EffectFrameExtent,
) -> Result<(usize, Vec<usize>), PreparedHeterogeneousEffectWorkError> {
    let frame_bytes = usize::try_from(frame_bytes(extent, EffectWorkingPrecision::Float32)?)
        .map_err(|_| PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
    let mut remaining = use_counts.clone();
    let mut live_materializations = HashSet::from([input_materialization]);
    let mut live_frames = 1_usize;
    let mut peak_owned_frames = live_frames;
    let mut reservations = Vec::with_capacity(dispatches.len());
    for dispatch in dispatches {
        let node = compiled.graph().node(dispatch.node).ok_or(
            PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: dispatch.node },
        )?;
        let is_mask_source = matches!(node.kind, EffectGraphNodeKind::MaskSource { .. });
        if dispatch.inputs.is_empty() && !is_mask_source {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedCpuOperation {
                    node: dispatch.node,
                },
            );
        }
        for input in dispatch.inputs.iter() {
            if !live_materializations.contains(input) {
                return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                    node: dispatch.node,
                });
            }
            let remaining_uses = remaining.get_mut(input).ok_or(
                PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: dispatch.node },
            )?;
            if *remaining_uses == 0 {
                return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                    node: dispatch.node,
                });
            }
            *remaining_uses -= 1;
            if *remaining_uses == 0 {
                live_materializations.remove(input);
            } else {
                live_frames = live_frames
                    .checked_add(1)
                    .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
                peak_owned_frames = peak_owned_frames.max(live_frames);
            }
        }

        let scratch_frames = cpu_node_scratch_frames(node)?;
        peak_owned_frames = peak_owned_frames.max(
            live_frames
                .checked_add(scratch_frames)
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?,
        );
        let node_peak = live_frames
            .checked_add(scratch_frames.max(usize::from(is_mask_source)))
            .and_then(|frames| frames.checked_mul(frame_bytes))
            .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
        let tile_scratch = match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. }
            | EffectGraphNodeKind::AuxiliaryEffect { op, .. } => {
                crate::adjustment::render_op_tile_scratch_bytes(op, extent.width(), extent.height())
            }
            _ => 0,
        };
        reservations.push(node_peak.saturating_add(tile_scratch));
        if is_mask_source {
            live_frames = live_frames
                .checked_add(1)
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
            peak_owned_frames = peak_owned_frames.max(live_frames);
        } else {
            live_frames = live_frames.checked_sub(dispatch.inputs.len().saturating_sub(1)).ok_or(
                PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix { node: dispatch.node },
            )?;
        }
        if !live_materializations.insert(dispatch.output) {
            return Err(PreparedHeterogeneousEffectWorkError::InvalidCpuPrefix {
                node: dispatch.node,
            });
        }
    }
    let output_set = output_materializations.iter().copied().collect::<HashSet<_>>();
    if output_set.len() != output_materializations.len()
        || live_frames != output_materializations.len()
        || live_materializations != output_set
        || remaining.iter().any(|(materialization, remaining)| {
            *remaining != usize::from(output_materializations.contains(materialization))
        })
    {
        return Err(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "cpu_dag_liveness_does_not_end_at_transfer_value",
            },
        );
    }
    let peak = frame_bytes
        .checked_mul(peak_owned_frames)
        .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
    Ok((
        peak.max(reservations.iter().copied().max().unwrap_or(0)),
        reservations,
    ))
}

fn prepare_gpu_suffix(
    compiled: &CompiledEffectGraph,
    plan: &CompiledEffectValueExecutionPlan,
    input_materializations: &[EffectMaterializationId],
    gpu_nodes: &[EffectGraphNodeId],
) -> Result<PreparedHeterogeneousGpuSuffix, PreparedHeterogeneousEffectWorkError> {
    let gpu_dispatches = plan
        .steps()
        .iter()
        .filter_map(|step| match step {
            EffectGraphExecutionStep::Dispatch {
                node,
                backend: EffectProcessingBackend::Gpu,
                precision: EffectWorkingPrecision::Float32,
                inputs,
                output,
                waits,
                signal,
                ..
            } => Some((
                *node,
                Arc::clone(inputs),
                *output,
                Arc::clone(waits),
                *signal,
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    if gpu_dispatches.len() != gpu_nodes.len()
        || gpu_dispatches.iter().map(|dispatch| dispatch.0).ne(gpu_nodes.iter().copied())
    {
        return Err(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "gpu_dispatches_do_not_match_compiled_schedule",
            },
        );
    }

    let mut produced = input_materializations.iter().copied().collect::<HashSet<_>>();
    if produced.len() != input_materializations.len() {
        return Err(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "gpu_suffix_input_materialization_reused",
            },
        );
    }
    for (node_id, inputs, output, waits, signal) in &gpu_dispatches {
        let node = compiled.graph().node(*node_id).ok_or(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "gpu_partition_node_missing",
            },
        )?;
        if !compiled.node_execution_modes(*node_id).is_some_and(|modes| {
            modes.contains(
                EffectProcessingBackend::Gpu,
                EffectWorkingPrecision::Float32,
            )
        }) {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "gpu_partition_node_is_not_admitted_for_gpu_f32",
                },
            );
        }
        let semantic_inputs = node.input_ids();
        if semantic_inputs.len() != inputs.len() || waits.len() != inputs.len() {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "gpu_dispatch_input_arity_changed",
                },
            );
        }
        for ((semantic_input, materialization_id), wait) in
            semantic_inputs.iter().zip(inputs.iter()).zip(waits.iter())
        {
            let materialization = plan.materialization(*materialization_id).ok_or(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "gpu_dispatch_input_materialization_missing",
                },
            )?;
            if materialization.value() != *semantic_input
                || materialization.completion() != *wait
                || !produced.contains(materialization_id)
            {
                return Err(
                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                        reason: "gpu_dispatch_input_does_not_match_the_compiled_graph",
                    },
                );
            }
        }
        let output_materialization = plan.materialization(*output).ok_or(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "gpu_dispatch_output_materialization_missing",
            },
        )?;
        if output_materialization.value() != *node_id
            || output_materialization.completion() != *signal
            || !produced.insert(*output)
        {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "gpu_dispatch_output_does_not_match_the_compiled_graph",
                },
            );
        }
    }
    if !produced.contains(&plan.output_materialization()) {
        return Err(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "gpu_suffix_does_not_produce_graph_output",
            },
        );
    }

    let dispatches = if gpu_nodes.is_empty() {
        if input_materializations != [plan.output_materialization()] {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "upload_only_suffix_must_be_the_exact_graph_output",
                },
            );
        }
        Vec::new()
    } else {
        match lower_effect_graph_nodes_to_gpu_plan(compiled, gpu_nodes) {
            Ok(fused) => {
                let first = gpu_dispatches.first().ok_or(
                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                        reason: "gpu_suffix_has_no_dispatch",
                    },
                )?;
                let last = gpu_dispatches.last().ok_or(
                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                        reason: "gpu_suffix_has_no_dispatch",
                    },
                )?;
                if input_materializations.len() != 1 || first.1.as_ref() != input_materializations {
                    return Err(
                        PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                            reason: "fused_gpu_suffix_does_not_consume_transfer",
                        },
                    );
                }
                vec![PreparedHeterogeneousGpuDispatch::PointChain {
                    nodes: Arc::from(gpu_nodes),
                    input: input_materializations[0],
                    output: last.2,
                    waits: Arc::clone(&first.3),
                    signal: last.4,
                    plan: Arc::new(fused),
                }]
            }
            Err(
                EffectGpuPlanBlocker::UnsupportedTopology { .. }
                | EffectGpuPlanBlocker::DisconnectedChain { .. }
                | EffectGpuPlanBlocker::TooManyOperations { .. }
                | EffectGpuPlanBlocker::NonPreservingColorDomain { .. }
                | EffectGpuPlanBlocker::UnsupportedColorDomainPlan { .. }
                | EffectGpuPlanBlocker::UnsupportedOperation { .. },
            ) => {
                gpu_dispatches
                    .iter()
                    .map(|(node_id, inputs, output, waits, signal)| {
                        let node = compiled.graph().node(*node_id).ok_or(
                            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                reason: "gpu_partition_node_missing",
                            },
                        )?;
                        let key_matte = match &node.kind {
                            EffectGraphNodeKind::DomainEffect { op, domain_contract, .. } =>
                                crate::GpuMatteSelection::for_graph_op(op, *domain_contract),
                            _ => None,
                        };
                        match &node.kind {
                        EffectGraphNodeKind::DomainEffect { op, domain_contract, .. }
                            if key_matte.is_some() || matches!(op, EffectRenderOp::Qualifier { .. }) =>
                        {
                            if inputs.len() != 1 {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_qualifier_dispatch_input_arity",
                                    },
                                );
                            }
                            let input_format = plan
                                .materialization(inputs[0])
                                .map(EffectValueMaterialization::residency)
                                .and_then(|residency| residency.format().exact_format());
                            let output_format = plan
                                .materialization(*output)
                                .map(EffectValueMaterialization::residency)
                                .and_then(|residency| residency.format().exact_format());
                            let scene_linear = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32,
                                EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            let alpha_mask = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32,
                                EffectColorDomain::AlphaMask,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            if *domain_contract
                                != (crate::EffectColorDomainContract {
                                    input: EffectColorDomain::SceneLinearRgb,
                                    output: EffectColorDomain::AlphaMask,
                                })
                                || input_format != Some(scene_linear)
                                || output_format != Some(alpha_mask)
                            {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_qualifier_dispatch_domain_mismatch",
                                    },
                                );
                            }
                            if let Some(producer) = key_matte {
                                return Ok(PreparedHeterogeneousGpuDispatch::KeyMatte {
                                    node: *node_id,
                                    input: inputs[0],
                                    output: *output,
                                    waits: Arc::clone(waits),
                                    signal: *signal,
                                    producer,
                                });
                            }
                            let EffectRenderOp::Qualifier { qualifier } = op else {
                                return Err(PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                    reason: "gpu_selection_kernel_unavailable",
                                });
                            };
                            Ok(PreparedHeterogeneousGpuDispatch::Qualifier {
                                node: *node_id,
                                input: inputs[0],
                                output: *output,
                                waits: Arc::clone(waits),
                                signal: *signal,
                                qualifier: Arc::clone(qualifier),
                            })
                        }
                        EffectGraphNodeKind::DomainEffect {
                            op: op @ EffectRenderOp::BoxBlur { .. },
                            domain_contract,
                            ..
                        } if *domain_contract == crate::box_blur::MATTE_FEATHER_DOMAIN => {
                            let kernel = crate::box_blur::MatteFeatherKernel::for_graph_op(op, *domain_contract)
                                .ok_or(PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                    reason: "gpu_matte_feather_kernel_unavailable",
                                })?;
                            let [input] = inputs.as_ref() else {
                                return Err(PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                    reason: "gpu_matte_feather_dispatch_input_arity",
                                });
                            };
                            let alpha_mask = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32,
                                EffectColorDomain::AlphaMask,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            if [input, output].into_iter().any(|id|
                                plan.materialization(*id)
                                    .and_then(|value| value.residency().format().exact_format())
                                    != Some(alpha_mask)
                            ) {
                                return Err(PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                    reason: "gpu_matte_feather_dispatch_domain_mismatch",
                                });
                            }
                            Ok(PreparedHeterogeneousGpuDispatch::MatteFeather {
                                node: *node_id, input: *input, output: *output, waits: Arc::clone(waits),
                                signal: *signal, kernel,
                            })
                        }
                        EffectGraphNodeKind::DomainEffect {
                            op: EffectRenderOp::MattePreview { invert },
                            domain_contract,
                            ..
                        } => {
                            if inputs.len() != 1 {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_matte_preview_dispatch_input_arity",
                                    },
                                );
                            }
                            let input_format = plan
                                .materialization(inputs[0])
                                .map(EffectValueMaterialization::residency)
                                .and_then(|residency| residency.format().exact_format());
                            let output_format = plan
                                .materialization(*output)
                                .map(EffectValueMaterialization::residency)
                                .and_then(|residency| residency.format().exact_format());
                            let scene_linear = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32,
                                EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            let alpha_mask = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32,
                                EffectColorDomain::AlphaMask,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            if *domain_contract
                                != (crate::EffectColorDomainContract {
                                    input: EffectColorDomain::AlphaMask,
                                    output: EffectColorDomain::SceneLinearRgb,
                                })
                                || input_format != Some(alpha_mask)
                                || output_format != Some(scene_linear)
                            {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_matte_preview_dispatch_domain_mismatch",
                                    },
                                );
                            }
                            Ok(PreparedHeterogeneousGpuDispatch::MattePreview {
                                node: *node_id,
                                input: inputs[0],
                                output: *output,
                                waits: Arc::clone(waits),
                                signal: *signal,
                                invert: *invert,
                            })
                        }
                        EffectGraphNodeKind::UnaryEffect { .. }
                        | EffectGraphNodeKind::DomainEffect { .. } => {
                            if inputs.len() != 1 {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_point_dispatch_input_arity",
                                    },
                                );
                            }
                            Ok(PreparedHeterogeneousGpuDispatch::PointChain {
                                nodes: Arc::from([*node_id]),
                                input: inputs[0],
                                output: *output,
                                waits: Arc::clone(waits),
                                signal: *signal,
                                plan: Arc::new(lower_effect_graph_node_to_gpu_point_plan(
                                    compiled, *node_id,
                                )?),
                            })
                        }
                        EffectGraphNodeKind::Blend { blend_mode, opacity, .. } => {
                            if inputs.len() != 2 {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_blend_dispatch_input_arity",
                                    },
                                );
                            }
                            Ok(PreparedHeterogeneousGpuDispatch::Blend {
                                node: *node_id,
                                base: inputs[0],
                                overlay: inputs[1],
                                output: *output,
                                waits: Arc::clone(waits),
                                signal: *signal,
                                opacity: *opacity,
                                blend_mode: *blend_mode,
                            })
                        }
                        EffectGraphNodeKind::AuxiliaryEffect {
                            op, role, sampling, output_matte, ..
                        } => {
                            let pass = crate::gpu_pipeline::lower_auxiliary_spatial_pass(
                                op, *role, *sampling, None, *output_matte,
                            )
                            .ok_or(
                                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                    reason: "gpu_auxiliary_dispatch_kernel_unavailable",
                                },
                            )?;
                            let [input, auxiliary] = inputs.as_ref() else {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_auxiliary_dispatch_input_arity",
                                    },
                                );
                            };
                            let format = |id| {
                                plan.materialization(id)
                                    .and_then(|value| value.residency().format().exact_format())
                            };
                            let exact = |domain| {
                                EffectValueFormat::new(
                                    EffectWorkingPrecision::Float32,
                                    domain,
                                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                                )
                            };
                            let scene_linear = exact(EffectColorDomain::SceneLinearRgb);
                            let output_format = if *output_matte {
                                exact(EffectColorDomain::AlphaMask)
                            } else {
                                scene_linear
                            };
                            let auxiliary_format = match role {
                                crate::AuxiliaryRole::Matte => exact(EffectColorDomain::AlphaMask),
                                crate::AuxiliaryRole::Layer | crate::AuxiliaryRole::Map => {
                                    scene_linear
                                }
                            };
                            if format(*input) != Some(scene_linear)
                                || format(*auxiliary) != Some(auxiliary_format)
                                || format(*output) != Some(output_format)
                            {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_auxiliary_dispatch_domain_mismatch",
                                    },
                                );
                            }
                            Ok(match pass {
                                crate::EffectGpuSpatialPass::FillMatte { .. } => {
                                    PreparedHeterogeneousGpuDispatch::FillMatte {
                                        node: *node_id,
                                        input: *input,
                                        mask: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::ChannelCombinerLayer { .. } => {
                                    PreparedHeterogeneousGpuDispatch::ChannelCombinerLayer {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::SetMatte { .. } => {
                                    PreparedHeterogeneousGpuDispatch::SetMatte {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::DisplacementMap { .. } => {
                                    PreparedHeterogeneousGpuDispatch::DisplacementMap {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::DifferenceMatte { .. } => {
                                    // The shared picture-and-auxiliary dispatch shape:
                                    // the pass itself carries the difference kernel, so
                                    // the renderer records it through the generic
                                    // auxiliary path.
                                    PreparedHeterogeneousGpuDispatch::ChannelCombinerLayer {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::Blend { .. } => {
                                    // The same shared picture-and-auxiliary dispatch
                                    // shape: the pass itself carries the blend kernel,
                                    // so the renderer records it through the generic
                                    // auxiliary path.
                                    PreparedHeterogeneousGpuDispatch::ChannelCombinerLayer {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::CompoundBlur { .. } => {
                                    // The same shared picture-and-auxiliary dispatch
                                    // shape: the pass itself carries the compound blur
                                    // kernel, so the renderer records it through the
                                    // generic auxiliary path.
                                    PreparedHeterogeneousGpuDispatch::ChannelCombinerLayer {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::Texturize { .. } => {
                                    // The same shared picture-and-auxiliary dispatch
                                    // shape: the pass itself carries the texturize
                                    // kernel, so the renderer records it through the
                                    // generic auxiliary path.
                                    PreparedHeterogeneousGpuDispatch::ChannelCombinerLayer {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::Glass { .. } => {
                                    PreparedHeterogeneousGpuDispatch::GlassMap {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::VectorBlur { .. } => {
                                    PreparedHeterogeneousGpuDispatch::VectorBlurMap {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::CameraLensBlur { .. } => {
                                    PreparedHeterogeneousGpuDispatch::CameraLensBlurMap {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::MultiIdMatte { .. } | crate::EffectGpuSpatialPass::DataMatte { .. } | crate::EffectGpuSpatialPass::AmbientOcclusion { .. } | crate::EffectGpuSpatialPass::ChannelExtract { .. } | crate::EffectGpuSpatialPass::FieldDepth { .. } => {
                                    PreparedHeterogeneousGpuDispatch::DataPlane {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::SurfaceMap { .. } | crate::EffectGpuSpatialPass::EnvironmentMap { .. } => {
                                    PreparedHeterogeneousGpuDispatch::SurfaceProjection {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                crate::EffectGpuSpatialPass::LightingEffects { .. } => {
                                    PreparedHeterogeneousGpuDispatch::LightingEffectsMap {
                                        node: *node_id,
                                        input: *input,
                                        auxiliary: *auxiliary,
                                        output: *output,
                                        waits: Arc::clone(waits),
                                        signal: *signal,
                                        pass,
                                    }
                                }
                                _ => return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_auxiliary_dispatch_kernel_unavailable",
                                    },
                                ),
                            })
                        }
                        EffectGraphNodeKind::Mask { invert, mask_op, .. } => {
                            if inputs.len() != 2 {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_mask_dispatch_input_arity",
                                    },
                                );
                            }
                            let input_format = plan
                                .materialization(inputs[0])
                                .map(EffectValueMaterialization::residency)
                                .and_then(|residency| residency.format().exact_format());
                            let mask_format = plan
                                .materialization(inputs[1])
                                .map(EffectValueMaterialization::residency)
                                .and_then(|residency| residency.format().exact_format());
                            let output_format = plan
                                .materialization(*output)
                                .map(EffectValueMaterialization::residency)
                                .and_then(|residency| residency.format().exact_format());
                            let scene_linear = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32,
                                EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            let alpha_mask = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32,
                                EffectColorDomain::AlphaMask,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            if input_format != Some(scene_linear)
                                || mask_format != Some(alpha_mask)
                                || output_format != Some(scene_linear)
                            {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_mask_dispatch_domain_mismatch",
                                    },
                                );
                            }
                            Ok(PreparedHeterogeneousGpuDispatch::Mask {
                                node: *node_id,
                                input: inputs[0],
                                mask: inputs[1],
                                output: *output,
                                waits: Arc::clone(waits),
                                signal: *signal,
                                invert: *invert,
                                mask_op: *mask_op,
                            })
                        }
                        EffectGraphNodeKind::MaskCombine { mask_op, .. } => {
                            if inputs.len() != 2 {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_mask_combine_dispatch_input_arity",
                                    },
                                );
                            }
                            let alpha_mask = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32,
                                EffectColorDomain::AlphaMask,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            if inputs.iter().copied().any(|input| {
                                plan.materialization(input)
                                    .map(EffectValueMaterialization::residency)
                                    .and_then(|residency| residency.format().exact_format())
                                    != Some(alpha_mask)
                            }) || plan
                                .materialization(*output)
                                .map(EffectValueMaterialization::residency)
                                .and_then(|residency| residency.format().exact_format())
                                != Some(alpha_mask)
                            {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_mask_combine_dispatch_domain_mismatch",
                                    },
                                );
                            }
                            Ok(PreparedHeterogeneousGpuDispatch::MaskCombine {
                                node: *node_id,
                                left: inputs[0],
                                right: inputs[1],
                                output: *output,
                                waits: Arc::clone(waits),
                                signal: *signal,
                                mask_op: *mask_op,
                            })
                        }
                        EffectGraphNodeKind::MatteMix { amount, .. } => {
                            if inputs.len() != 3 {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_matte_mix_dispatch_input_arity",
                                    },
                                );
                            }
                            let scene_linear = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32,
                                EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            let alpha_mask = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32,
                                EffectColorDomain::AlphaMask,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            let formats = inputs
                                .iter()
                                .map(|input| {
                                    plan.materialization(*input)
                                        .map(EffectValueMaterialization::residency)
                                        .and_then(|residency| residency.format().exact_format())
                                })
                                .collect::<Vec<_>>();
                            let output_format = plan
                                .materialization(*output)
                                .map(EffectValueMaterialization::residency)
                                .and_then(|residency| residency.format().exact_format());
                            if formats.as_slice()
                                != [Some(scene_linear), Some(scene_linear), Some(alpha_mask)]
                                || output_format != Some(scene_linear)
                            {
                                return Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_matte_mix_dispatch_domain_mismatch",
                                    },
                                );
                            }
                            Ok(PreparedHeterogeneousGpuDispatch::MatteMix {
                                node: *node_id,
                                base: inputs[0],
                                graded: inputs[1],
                                matte: inputs[2],
                                amount: *amount,
                                output: *output,
                                waits: Arc::clone(waits),
                                signal: *signal,
                            })
                        }
                        EffectGraphNodeKind::PreviewWindow { window, .. } => {
                            let [original, processed] = inputs.as_ref() else {
                                return Err(PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                    reason: "gpu_preview_window_dispatch_input_arity",
                                });
                            };
                            let scene_linear = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32, EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            if [*original, *processed, *output].into_iter().any(|id| {
                                plan.materialization(id).map(EffectValueMaterialization::residency)
                                    .and_then(|residency| residency.format().exact_format()) != Some(scene_linear)
                            }) {
                                return Err(PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                    reason: "gpu_preview_window_dispatch_domain_mismatch",
                                });
                            }
                            Ok(PreparedHeterogeneousGpuDispatch::PreviewWindow {
                                node: *node_id, original: *original, processed: *processed, window: *window,
                                output: *output, waits: Arc::clone(waits), signal: *signal,
                            })
                        }
                        EffectGraphNodeKind::GrainSampleBoxes { placement, .. } => {
                            let boxes = placement.boxes().ok_or(
                                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                    reason: "gpu_grain_sample_boxes_unbound",
                                },
                            )?;
                            let [input] = inputs.as_ref() else {
                                return Err(PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape { reason: "gpu_grain_sample_boxes_input_arity" });
                            };
                            let expected = EffectValueFormat::new(
                                EffectWorkingPrecision::Float32, EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            );
                            if [input, output].into_iter().any(|id| {
                                plan.materialization(*id).and_then(|value| value.residency().format().exact_format()) != Some(expected)
                            }) {
                                return Err(PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape { reason: "gpu_grain_sample_boxes_domain_mismatch" });
                            }
                            Ok(PreparedHeterogeneousGpuDispatch::GrainSampleBoxes {
                                node: *node_id, input: *input, boxes: Arc::clone(boxes), output: *output,
                                waits: Arc::clone(waits), signal: *signal,
                            })
                        }
                        EffectGraphNodeKind::MultiInput { blend_mode, opacity, .. } => {
                            match inputs.len() {
                                0 => Err(
                                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                        reason: "gpu_multi_input_dispatch_requires_an_input",
                                    },
                                ),
                                1 => Ok(PreparedHeterogeneousGpuDispatch::Copy {
                                    node: *node_id,
                                    input: inputs[0],
                                    output: *output,
                                    waits: Arc::clone(waits),
                                    signal: *signal,
                                }),
                                _ => Ok(PreparedHeterogeneousGpuDispatch::MultiInput {
                                    node: *node_id,
                                    inputs: Arc::clone(inputs),
                                    output: *output,
                                    waits: Arc::clone(waits),
                                    signal: *signal,
                                    opacity: *opacity,
                                    blend_mode: *blend_mode,
                                }),
                            }
                        }
                        _ => Err(
                            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                                reason: "gpu_dag_contains_unimplemented_node",
                            },
                        ),
                    }
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
            Err(error) => return Err(error.into()),
        }
    };
    let mut use_counts = HashMap::<EffectMaterializationId, usize>::new();
    for dispatch in &dispatches {
        dispatch.try_for_each_input(|input| {
            let count = use_counts.entry(input).or_default();
            *count = count
                .checked_add(1)
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
            Ok::<(), PreparedHeterogeneousEffectWorkError>(())
        })?;
    }
    let mut steps = Vec::new();
    for dispatch in dispatches {
        let signal = dispatch.signal();
        let mut releases = Vec::new();
        dispatch.try_for_each_input(|input| {
            let remaining = use_counts.get_mut(&input).ok_or(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "gpu_suffix_input_use_count_missing",
                },
            )?;
            *remaining = remaining.checked_sub(1).ok_or(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "gpu_suffix_input_use_count_underflow",
                },
            )?;
            if *remaining == 0 && input != plan.output_materialization() {
                releases.push(input);
            }
            Ok::<(), PreparedHeterogeneousEffectWorkError>(())
        })?;
        steps.push(PreparedHeterogeneousGpuStep::Dispatch(dispatch));
        steps.extend(releases.into_iter().map(|materialization| {
            PreparedHeterogeneousGpuStep::Release { materialization, after: signal }
        }));
    }
    if use_counts.values().any(|remaining| *remaining != 0) {
        return Err(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "gpu_suffix_use_count_did_not_close",
            },
        );
    }
    let mut node_ids = Vec::new();
    for step in &steps {
        if let PreparedHeterogeneousGpuStep::Dispatch(dispatch) = step {
            dispatch.append_nodes(&mut node_ids);
        }
    }
    if node_ids != gpu_nodes {
        return Err(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "prepared_gpu_suffix_changed_node_order",
            },
        );
    }
    Ok(PreparedHeterogeneousGpuSuffix {
        input_materializations: Arc::from(input_materializations),
        output_materialization: plan.output_materialization(),
        steps: steps.into(),
        node_ids: node_ids.into(),
    })
}

fn validate_cpu_dag_gpu_tail_partition(
    compiled: &CompiledEffectGraph,
    plan: &CompiledEffectValueExecutionPlan,
    cpu_dispatches: &[PreparedCpuGraphDispatch],
    cpu_output_materializations: &[EffectMaterializationId],
    gpu_nodes: &[EffectGraphNodeId],
) -> Result<(), PreparedHeterogeneousEffectWorkError> {
    let source = compiled
        .schedule()
        .ordered_nodes
        .iter()
        .copied()
        .find(|node_id| {
            matches!(
                compiled.graph().node(*node_id).map(|node| &node.kind),
                Some(EffectGraphNodeKind::Source)
            )
        })
        .ok_or(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "compiled_source_missing",
            },
        )?;
    if plan.input_value() != source {
        return Err(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "cpu_input_materialization_is_not_the_compiled_source",
            },
        );
    }
    let scheduled = compiled
        .schedule()
        .ordered_nodes
        .iter()
        .copied()
        .filter(|node_id| *node_id != source)
        .collect::<Vec<_>>();
    let partition = cpu_dispatches
        .iter()
        .map(|dispatch| dispatch.node)
        .chain(gpu_nodes.iter().copied())
        .collect::<Vec<_>>();
    if partition != scheduled {
        return Err(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "cpu_gpu_partition_does_not_cover_the_compiled_schedule",
            },
        );
    }

    let mut produced = HashSet::from([plan.input_materialization()]);
    for dispatch in cpu_dispatches {
        let node = compiled.graph().node(dispatch.node).ok_or(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "cpu_partition_node_missing",
            },
        )?;
        if !compiled.node_execution_modes(dispatch.node).is_some_and(|modes| {
            modes.contains(
                EffectProcessingBackend::Cpu,
                EffectWorkingPrecision::Float32,
            )
        }) {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "cpu_partition_node_is_not_admitted_for_cpu_f32",
                },
            );
        }
        cpu_node_scratch_frames(node)?;
        let semantic_inputs = node.input_ids();
        if semantic_inputs.len() != dispatch.inputs.len() {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "cpu_dispatch_input_arity_changed",
                },
            );
        }
        for (semantic_input, materialization_id) in
            semantic_inputs.iter().zip(dispatch.inputs.iter())
        {
            let materialization = plan.materialization(*materialization_id).ok_or(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "cpu_dispatch_input_materialization_missing",
                },
            )?;
            if materialization.value() != *semantic_input || !produced.contains(materialization_id)
            {
                return Err(
                    PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                        reason: "cpu_dispatch_input_does_not_match_the_compiled_graph",
                    },
                );
            }
        }
        let output = plan.materialization(dispatch.output).ok_or(
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "cpu_dispatch_output_materialization_missing",
            },
        )?;
        if output.value() != dispatch.node || !produced.insert(dispatch.output) {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "cpu_dispatch_output_does_not_match_the_compiled_graph",
                },
            );
        }
    }
    for output_materialization in cpu_output_materializations {
        if plan.materialization(*output_materialization).is_none()
            || !produced.contains(output_materialization)
        {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "cpu_transfer_materialization_missing",
                },
            );
        }
    }
    Ok(())
}

fn cpu_materialization_use_counts(
    dispatches: &[PreparedCpuGraphDispatch],
    output_materializations: &[EffectMaterializationId],
) -> Result<HashMap<EffectMaterializationId, usize>, PreparedHeterogeneousEffectWorkError> {
    let mut use_counts = HashMap::new();
    for dispatch in dispatches {
        for input in dispatch.inputs.iter().copied() {
            let count = use_counts.entry(input).or_insert(0_usize);
            *count = count
                .checked_add(1)
                .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
        }
    }
    for output in output_materializations {
        let count = use_counts.entry(*output).or_insert(0_usize);
        *count = count
            .checked_add(1)
            .ok_or(PreparedHeterogeneousEffectWorkError::InputSizeOverflow)?;
    }
    Ok(use_counts)
}

pub(crate) fn cpu_node_scratch_frames(
    node: &crate::EffectGraphNode,
) -> Result<usize, PreparedHeterogeneousEffectWorkError> {
    match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op, .. }
        | EffectGraphNodeKind::DomainEffect { op, .. } => match op {
            crate::EffectRenderOp::GaussianBlur { .. }
            | crate::EffectRenderOp::GaussianBlurControlled { .. }
            | crate::EffectRenderOp::Sharpen { .. }
            | crate::EffectRenderOp::ChromaticAberration { .. }
            | crate::EffectRenderOp::PrismBlur { .. }
            | crate::EffectRenderOp::ColorAdjust { .. }
            | crate::EffectRenderOp::ExposureGrade { .. }
            | crate::EffectRenderOp::WhiteBalance { .. }
            | crate::EffectRenderOp::WhiteBalanceWorkbook { .. }
            | crate::EffectRenderOp::Primaries { .. }
            | crate::EffectRenderOp::HdrGrading { .. }
            | crate::EffectRenderOp::AscCdl { .. }
            | crate::EffectRenderOp::GamutCompression { .. }
            | crate::EffectRenderOp::GamutLimiter { .. }
            | crate::EffectRenderOp::HighlightRecovery { .. }
            | crate::EffectRenderOp::ColorCurves { .. }
            | crate::EffectRenderOp::HueSaturationLightness { .. }
            | crate::EffectRenderOp::ChromaKey { .. }
            | crate::EffectRenderOp::ChromaKeyWorkbook { .. }
            | crate::EffectRenderOp::LumaKeyMatte { .. }
            | crate::EffectRenderOp::Qualifier { .. }
            | crate::EffectRenderOp::QualifierKeyer { .. }
            | crate::EffectRenderOp::MattePreview { .. }
            | crate::EffectRenderOp::Vignette { .. }
            | crate::EffectRenderOp::Grain { .. }
            | crate::EffectRenderOp::FilmGrain { .. }
            | crate::EffectRenderOp::ShadowHighlight { .. }
            | crate::EffectRenderOp::ShadowHighlightTemporal { .. }
            | crate::EffectRenderOp::ColorCompressor { .. }
            | crate::EffectRenderOp::GamutMapping { .. }
            | crate::EffectRenderOp::ThreeWayColor { .. }
            | crate::EffectRenderOp::LumetriColor { .. }
            | crate::EffectRenderOp::Invert { .. }
            | crate::EffectRenderOp::BoxBlur { .. }
            | crate::EffectRenderOp::HueSaturation { .. }
            | crate::EffectRenderOp::BlackAndWhite { .. }
            | crate::EffectRenderOp::ShiftChannels { .. }
            | crate::EffectRenderOp::DirectionalBlur { .. }
            | crate::EffectRenderOp::ChannelMixer { .. }
            | crate::EffectRenderOp::FindEdges { .. }
            | crate::EffectRenderOp::DropShadow { .. }
            | crate::EffectRenderOp::UnsharpMask { .. }
            | crate::EffectRenderOp::Threshold { .. }
            | crate::EffectRenderOp::Tint { .. }
            | crate::EffectRenderOp::Vibrance { .. }
            | crate::EffectRenderOp::Tritone { .. }
            | crate::EffectRenderOp::Mosaic { .. }
            | crate::EffectRenderOp::Posterize { .. }
            | crate::EffectRenderOp::MotionTile { .. }
            | crate::EffectRenderOp::Kaleidoscope { .. }
            | crate::EffectRenderOp::Bevel { .. }
            | crate::EffectRenderOp::Scatter { .. }
            | crate::EffectRenderOp::RadialBlur { .. }
            | crate::EffectRenderOp::Mirror { .. }
            | crate::EffectRenderOp::PolarCoordinates { .. }
            | crate::EffectRenderOp::Flip { .. }
            | crate::EffectRenderOp::Ripple { .. }
            | crate::EffectRenderOp::WaveWarp { .. }
            | crate::EffectRenderOp::LensDistortion { .. }
            | crate::EffectRenderOp::LensFlare { .. }
            | crate::EffectRenderOp::Bulge { .. }
            | crate::EffectRenderOp::Split { .. }
            | crate::EffectRenderOp::LinearColorKey { .. }
            | crate::EffectRenderOp::Extract { .. }
            | crate::EffectRenderOp::BrightnessContrast { .. }
            | crate::EffectRenderOp::Levels { .. }
            | crate::EffectRenderOp::Transform { .. }
            | crate::EffectRenderOp::CornerPin { .. }
            | crate::EffectRenderOp::StabilizationWarp { .. }
            | crate::EffectRenderOp::TurbulentDisplace { .. }
            | crate::EffectRenderOp::Deband { .. }
            | crate::EffectRenderOp::Glow { .. }
            | crate::EffectRenderOp::FractalNoise { .. }
            | crate::EffectRenderOp::Keylight { .. }
            | crate::EffectRenderOp::MatteRefine { .. }
            | crate::EffectRenderOp::Ramp { .. }
            | crate::EffectRenderOp::Arithmetic { .. }
            | crate::EffectRenderOp::LeaveColor { .. }
            | crate::EffectRenderOp::ChangeToColor { .. }
            | crate::EffectRenderOp::BroadcastSafe { .. }
            | crate::EffectRenderOp::HdrToneMapping { .. }
            | crate::EffectRenderOp::Choker { .. }
            | crate::EffectRenderOp::TestSignals { .. }
            | crate::EffectRenderOp::FourColorGradient { .. }
            | crate::EffectRenderOp::Checkerboard { .. }
            | crate::EffectRenderOp::CellPattern { .. }
            | crate::EffectRenderOp::Fractal { .. }
            | crate::EffectRenderOp::RemoveColorMatting { .. }
            | crate::EffectRenderOp::PhotoFilter { .. }
            | crate::EffectRenderOp::Equalize { .. }
            | crate::EffectRenderOp::AutoCorrect { .. }
            | crate::EffectRenderOp::AutoCorrectTemporal { .. }
            | crate::EffectRenderOp::PaintBucket { .. }
            | crate::EffectRenderOp::PixelPolly { .. }
            | crate::EffectRenderOp::BallAction { .. }
            | crate::EffectRenderOp::Plasma { .. }
            | crate::EffectRenderOp::Vegas { .. }
            | crate::EffectRenderOp::JpegDamage { .. }
            | crate::EffectRenderOp::Colorama { .. }
            | crate::EffectRenderOp::KeyCleaner { .. }
            | crate::EffectRenderOp::SmartBlur { .. }
            | crate::EffectRenderOp::SpatialGrain { .. }
            | crate::EffectRenderOp::BilateralBlur { .. }
            | crate::EffectRenderOp::ChromaticAberrationRemoval { .. }
            | crate::EffectRenderOp::Basic3D { .. }
            | crate::EffectRenderOp::CameraView { .. }
            | crate::EffectRenderOp::BlankingFill { .. }
            | crate::EffectRenderOp::Deinterlace { .. }
            | crate::EffectRenderOp::Watercolor { .. }
            | crate::EffectRenderOp::Scanlines { .. }
            | crate::EffectRenderOp::Abstraction { .. }
            | crate::EffectRenderOp::Cartoon { .. }
            | crate::EffectRenderOp::RadialShadow { .. }
            | crate::EffectRenderOp::FilmLook { .. }
            | crate::EffectRenderOp::ZoomBlur { .. }
            | crate::EffectRenderOp::PageTurn { .. }
            | crate::EffectRenderOp::LightLeak { .. }
            | crate::EffectRenderOp::ColorDifferenceKey { .. }
            | crate::EffectRenderOp::CineonConverter { .. }
            | crate::EffectRenderOp::ChromaticAdaptation { .. }
            | crate::EffectRenderOp::StarBurst { .. }
            | crate::EffectRenderOp::ColorSpaceTransform { .. }
            | crate::EffectRenderOp::OcioColorSpaceTransform { .. }
            | crate::EffectRenderOp::AcesTransform { .. }
            | crate::EffectRenderOp::LightSweep { .. }
            | crate::EffectRenderOp::Beam { .. }
            | crate::EffectRenderOp::Strobe { .. }
            | crate::EffectRenderOp::Highlight { .. }
            | crate::EffectRenderOp::VrConverter { .. }
            | crate::EffectRenderOp::GrowBounds { .. }
            | crate::EffectRenderOp::Smear { .. }
            | crate::EffectRenderOp::Reshape { .. }
            | crate::EffectRenderOp::DetailPreservingUpscale { .. }
            | crate::EffectRenderOp::Glass { .. }
            | crate::EffectRenderOp::VectorBlur { .. }
            | crate::EffectRenderOp::LightRays { .. }
            | crate::EffectRenderOp::CameraLensBlur { .. }
            | crate::EffectRenderOp::DepthBlur { .. }
            | crate::EffectRenderOp::AdvancedLightning { .. }
            | crate::EffectRenderOp::Paint { .. }
            | crate::EffectRenderOp::Liquify { .. }
            | crate::EffectRenderOp::DeadPixelFixer { .. }
            | crate::EffectRenderOp::FilmDamage { .. }
            | crate::EffectRenderOp::EnvironmentMap { .. }
            | crate::EffectRenderOp::SurfaceMap { .. }
            | crate::EffectRenderOp::LightingEffects { .. }
            | crate::EffectRenderOp::DisplacementMap { .. }
            | crate::EffectRenderOp::DifferenceMatte { .. }
            | crate::EffectRenderOp::Blend { .. }
            | crate::EffectRenderOp::CompoundArithmetic { .. }
            | crate::EffectRenderOp::Calculations { .. }
            | crate::EffectRenderOp::SetChannels { .. }
            | crate::EffectRenderOp::AnaglyphStereo { .. }
            | crate::EffectRenderOp::CleanPlate { .. }
            | crate::EffectRenderOp::MultiIdMatte { .. }
            | crate::EffectRenderOp::DataMatte { .. }
            | crate::EffectRenderOp::ChannelExtract { .. }
            | crate::EffectRenderOp::AmbientOcclusion { .. }
            | crate::EffectRenderOp::FieldDepth { .. }
            | crate::EffectRenderOp::CompoundBlur { .. }
            | crate::EffectRenderOp::Texturize { .. }
            | crate::EffectRenderOp::PictureInPicture { .. }
            | crate::EffectRenderOp::InnerOuterKey { .. }
            | crate::EffectRenderOp::Shape { .. }
            | crate::EffectRenderOp::SolidComposite { .. }
            | crate::EffectRenderOp::ChannelCombiner { .. }
            | crate::EffectRenderOp::SetMatte { .. }
            | crate::EffectRenderOp::Grid { .. }
            | crate::EffectRenderOp::CircleEllipse { .. }
            | crate::EffectRenderOp::CircleEllipseV2 { .. }
            | crate::EffectRenderOp::MaskPathStroke { .. }
            | crate::EffectRenderOp::ParticleSystem { .. }
            | crate::EffectRenderOp::PointTrails { .. }
            | crate::EffectRenderOp::MotionWarp { .. }
            | crate::EffectRenderOp::Stroke { .. }
            | crate::EffectRenderOp::Fill { .. }
            | crate::EffectRenderOp::ColorBalance { .. }
            | crate::EffectRenderOp::Minimax { .. }
            | crate::EffectRenderOp::SpillSuppressor { .. }
            | crate::EffectRenderOp::ChannelBlur { .. }
            | crate::EffectRenderOp::ColorOffset { .. }
            | crate::EffectRenderOp::Convolution { .. }
            | crate::EffectRenderOp::Offset { .. }
            | crate::EffectRenderOp::Twirl { .. }
            | crate::EffectRenderOp::Noise { .. }
            | crate::EffectRenderOp::Spherize { .. }
            | crate::EffectRenderOp::Magnify { .. }
            | crate::EffectRenderOp::Dent { .. }
            | crate::EffectRenderOp::Warp { .. }
            | crate::EffectRenderOp::GridWarp { .. }
            | crate::EffectRenderOp::BezierWarp { .. }
            | crate::EffectRenderOp::VrRotateSphere { .. }
            | crate::EffectRenderOp::VrSphereToPlane { .. }
            | crate::EffectRenderOp::VrProject2D { .. }
            | crate::EffectRenderOp::WireRemoval { .. }
            | crate::EffectRenderOp::SimpleWireRemoval { .. }
            | crate::EffectRenderOp::RoughenEdges { .. }
            | crate::EffectRenderOp::EyedropperFill { .. }
            | crate::EffectRenderOp::Median { .. }
            | crate::EffectRenderOp::DustScratches { .. }
            | crate::EffectRenderOp::SelectiveColor { .. }
            | crate::EffectRenderOp::BrushStrokes { .. }
            | crate::EffectRenderOp::ColorEmboss { .. }
            | crate::EffectRenderOp::Emboss { .. }
            | crate::EffectRenderOp::Crop { .. }
            | crate::EffectRenderOp::CropControlled { .. }
            | crate::EffectRenderOp::VignetteControlled { .. }
            | crate::EffectRenderOp::Lut3D { .. }
            | crate::EffectRenderOp::ColorProfileConverter { .. }
            | crate::EffectRenderOp::Custom { processor: Some(_), .. } => {
                Ok(render_op_f32_scratch_frames(op))
            }
            crate::EffectRenderOp::TemporalFrameBlend { .. }
            | crate::EffectRenderOp::TemporalFrameResample { .. }
            | crate::EffectRenderOp::TemporalGrain { .. }
            | crate::EffectRenderOp::MotionBlur { .. }
            | crate::EffectRenderOp::MotionDeblur { .. }
            | crate::EffectRenderOp::MotionInterpolate { .. }
            | crate::EffectRenderOp::Deflicker { .. }
            | crate::EffectRenderOp::VideoCollage { .. }
            | crate::EffectRenderOp::Caustics { .. }
            | crate::EffectRenderOp::CardDance { .. }
            | crate::EffectRenderOp::Shatter { .. }
            | crate::EffectRenderOp::Foam { .. }
            | crate::EffectRenderOp::TimeDisplacement { .. }
            | crate::EffectRenderOp::WaveWorld { .. }
            | crate::EffectRenderOp::Fog3D { .. }
            | crate::EffectRenderOp::Custom { processor: None, .. } => {
                Err(PreparedHeterogeneousEffectWorkError::UnsupportedCpuOperation { node: node.id })
            }
        },
        EffectGraphNodeKind::Blend { .. }
        | EffectGraphNodeKind::Mask { .. }
        | EffectGraphNodeKind::MaskSource { .. }
        | EffectGraphNodeKind::MaskCombine { .. }
        | EffectGraphNodeKind::MatteMix { .. }
        | EffectGraphNodeKind::PreviewWindow { .. }
        | EffectGraphNodeKind::GrainSampleBoxes { .. } => Ok(0),
        EffectGraphNodeKind::ExternalInput { .. } => Ok(0),
        EffectGraphNodeKind::AuxiliaryEffect { op, .. } => {
            Ok(crate::adjustment::render_op_f32_scratch_frames(op)
                + crate::render_op_auxiliary_scratch_frames(op))
        }
        EffectGraphNodeKind::MultiInput { inputs, .. } if !inputs.is_empty() => Ok(0),
        EffectGraphNodeKind::Source
        | EffectGraphNodeKind::CustomSource { .. }
        | EffectGraphNodeKind::MultiSource { .. }
        | EffectGraphNodeKind::MultiInput { .. } => {
            Err(PreparedHeterogeneousEffectWorkError::UnsupportedCpuOperation { node: node.id })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        adjustment::apply_render_op_f32,
        compile_reference_render_graph,
        mask::{MaskOp, MaskShape},
        register_effect_definition, EffectColorDomainContract, EffectDefinition,
        EffectExecutionContract, EffectExecutionSessionConfig, EffectExecutionTransfer,
        EffectGraphBuilder, EffectGraphBuilderState, EffectGraphPreparer, EffectNodeExt,
        EffectRenderOp, PreparedEffectEvaluator, PreparedEffectProgram,
    };
    use mondrian_core::{
        automation::PropertyValue,
        effect_data::{EffectNode, EffectType},
        types::BlendMode,
        TimelineTime, WorkingColorSpace,
    };

    const CPU_LANE: EffectExecutionLaneId = EffectExecutionLaneId::new(1);
    const GPU_LANE: EffectExecutionLaneId = EffectExecutionLaneId::new(2);

    fn test_environment() -> EffectExecutionEnvironment {
        EffectExecutionEnvironment::new(
            Arc::from([
                EffectExecutionLane::new(
                    CPU_LANE,
                    EffectProcessingBackend::Cpu,
                    crate::EffectWorkingPrecisions::FLOAT32,
                    10,
                ),
                EffectExecutionLane::new(
                    GPU_LANE,
                    EffectProcessingBackend::Gpu,
                    crate::EffectWorkingPrecisions::FLOAT32,
                    1,
                ),
            ]),
            Arc::from([
                EffectExecutionTransfer::new(
                    CPU_LANE,
                    EffectWorkingPrecision::Float32,
                    GPU_LANE,
                    EffectWorkingPrecision::Float32,
                    2,
                ),
                EffectExecutionTransfer::new(
                    GPU_LANE,
                    EffectWorkingPrecision::Float32,
                    CPU_LANE,
                    EffectWorkingPrecision::Float32,
                    3,
                ),
            ]),
        )
        .expect("test environment")
    }

    fn generous_budget() -> EffectGraphExecutionBudget {
        EffectGraphExecutionBudget::new(
            512 * 1024 * 1024,
            512 * 1024 * 1024,
            1024 * 1024 * 1024,
            128,
            256,
        )
    }

    fn request(extent: EffectFrameExtent) -> EffectGraphExecutionRequest {
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        EffectGraphExecutionRequest::new(
            extent,
            EffectValueResidency::new(CPU_LANE, format),
            EffectValueResidency::new(GPU_LANE, format),
            generous_budget(),
        )
    }

    fn tracer_graph() -> Arc<CompiledEffectGraph> {
        let mut correction = EffectNode::with_defaults(EffectType::BasicCorrection);
        correction
            .set_static_value_by_parameter(
                &EffectType::BasicCorrection
                    .parameter_id("master_exposure")
                    .expect("built-in exposure parameter"),
                PropertyValue::Float(0.25),
            )
            .expect("enable Basic Correction tracer operation");
        let mut grain = EffectNode::with_defaults(EffectType::Grain);
        // These heterogeneous tracer tests intentionally exercise the frozen
        // legacy amount-only Grain dialect (GPU point tail); a fresh default
        // Grain node is now the additive v2 CPU-only op.
        grain.properties = crate::effect::legacy_grain_properties();
        grain
            .set_static_value_by_parameter(
                &EffectType::Grain
                    .parameter_id("amount")
                    .expect("built-in grain amount parameter"),
                PropertyValue::Float(0.2),
            )
            .expect("enable Grain tracer operation");
        let effects = [
            EffectNode::with_defaults(EffectType::GaussianBlur),
            correction,
            grain,
        ];
        PreparedEffectProgram::prepare(&effects, &[], WorkingColorSpace::LinearRec2020)
            .expect("prepared tracer effects")
            .evaluate(TimelineTime::ZERO)
            .expect("compiled tracer graph")
    }

    fn cpu_dag_to_gpu_tail_graph() -> Arc<CompiledEffectGraph> {
        static NEXT_DEFINITION_ID: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let definition_id = NEXT_DEFINITION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let cpu_type =
            EffectType::External(format!("test.heterogeneous.cpu-dag.{definition_id}.cpu"));
        let gpu_type =
            EffectType::External(format!("test.heterogeneous.cpu-dag.{definition_id}.gpu"));
        register_effect_definition(
            EffectDefinition::new(
                cpu_type.key(),
                "CPU DAG stage",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                ..EffectExecutionContract::IDENTITY
            })
            .with_branching_graph_builder(Arc::new(|_, _, graph| {
                let source = graph.current_output();
                let left = graph.add_unary_from(
                    source,
                    EffectRenderOp::ColorAdjust {
                        exposure: 0.5,
                        contrast: 1.0,
                        saturation: 1.0,
                        working_color_space: WorkingColorSpace::LinearRec2020,
                    },
                );
                let right = graph.add_unary_from(
                    source,
                    EffectRenderOp::Vignette { intensity: 0.2, feather: 0.75 },
                );
                let output = graph.add_blend(left, right, BlendMode::Screen, 0.35);
                graph.set_current_output(output);
                Ok(())
            })),
        )
        .expect("register CPU DAG definition");
        register_effect_definition(
            EffectDefinition::new(
                gpu_type.key(),
                "GPU point tail",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::GPU_F32,
                determinism: crate::EffectDeterminism::FrameSeeded,
                ..EffectExecutionContract::IDENTITY
            })
            .with_graph_builder(Arc::new(|_, _, graph| {
                graph.append_unary(EffectRenderOp::Grain { amount: 0.1 });
                Ok(())
            })),
        )
        .expect("register GPU-tail definition");

        PreparedEffectProgram::prepare(
            &[EffectNode::new(cpu_type), EffectNode::new(gpu_type)],
            &[],
            WorkingColorSpace::LinearRec2020,
        )
        .expect("prepare CPU-DAG/GPU-tail program")
        .evaluate(TimelineTime::ZERO)
        .expect("compile CPU-DAG/GPU-tail graph")
    }

    fn mask_source_to_gpu_tail_graph() -> Arc<CompiledEffectGraph> {
        static NEXT_DEFINITION_ID: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let definition_id = NEXT_DEFINITION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mask_type = EffectType::External(format!(
            "test.heterogeneous.mask-source.{definition_id}.cpu"
        ));
        let gpu_type = EffectType::External(format!(
            "test.heterogeneous.mask-source.{definition_id}.gpu"
        ));
        register_effect_definition(
            EffectDefinition::new(
                mask_type.key(),
                "CPU Mask stage",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                ..EffectExecutionContract::IDENTITY
            })
            .with_branching_graph_builder(Arc::new(|_, _, graph| {
                let input = graph.current_output();
                let mask = graph.add_mask_source(
                    MaskShape::Rectangle {
                        x: 0.0,
                        y: 0.0,
                        width: 1.0,
                        height: 1.0,
                        corner_radius: 0.0,
                    },
                    0.0,
                    0.0,
                    0.5,
                );
                let output = graph.add_mask(input, mask, false, MaskOp::Add);
                graph.set_current_output(output);
                Ok(())
            })),
        )
        .expect("register CPU Mask definition");
        register_effect_definition(
            EffectDefinition::new(
                gpu_type.key(),
                "GPU point tail",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::GPU_F32,
                determinism: crate::EffectDeterminism::FrameSeeded,
                ..EffectExecutionContract::IDENTITY
            })
            .with_graph_builder(Arc::new(|_, _, graph| {
                graph.append_unary(EffectRenderOp::Grain { amount: 0.0 });
                Ok(())
            })),
        )
        .expect("register GPU-tail definition");

        PreparedEffectProgram::prepare(
            &[EffectNode::new(mask_type), EffectNode::new(gpu_type)],
            &[],
            WorkingColorSpace::LinearRec2020,
        )
        .expect("prepare CPU-Mask/GPU-tail program")
        .evaluate(TimelineTime::ZERO)
        .expect("compile CPU-Mask/GPU-tail graph")
    }

    fn cpu_mask_source_to_gpu_mask_graph(
        invert: bool,
        mask_op: MaskOp,
    ) -> Arc<CompiledEffectGraph> {
        let mut graph = EffectGraphBuilderState::new();
        let source = graph.source();
        let filtered = graph.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let mask = graph.add_mask_source(
            MaskShape::Rectangle {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
                corner_radius: 0.0,
            },
            0.0,
            0.0,
            0.35,
        );
        let output = graph.add_mask(filtered, mask, invert, mask_op);
        graph.set_current_output(output);
        compile_reference_render_graph(graph.finish()).expect("compile GPU Mask graph")
    }

    fn lifetime_partition_graph(
        resource_lifetime: EffectResourceLifetime,
    ) -> Arc<CompiledEffectGraph> {
        static NEXT_DEFINITION_ID: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let definition_id = NEXT_DEFINITION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let cpu_type = EffectType::External(format!(
            "test.heterogeneous.resource-lifetime.{definition_id}.cpu"
        ));
        let gpu_type = EffectType::External(format!(
            "test.heterogeneous.resource-lifetime.{definition_id}.gpu"
        ));
        let cpu_definition = EffectDefinition::new(
            cpu_type.key(),
            "CPU lifetime stage",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            resource_lifetime,
            ..EffectExecutionContract::IDENTITY
        });
        let cpu_definition = if resource_lifetime == EffectResourceLifetime::PreparedProgram {
            let preparer: EffectGraphPreparer = Arc::new(|_, _, _| {
                let evaluator: EffectGraphBuilder = Arc::new(|_, _, graph| {
                    graph.append_unary(EffectRenderOp::Vignette { intensity: 0.25, feather: 0.5 });
                    Ok(())
                });
                Ok(PreparedEffectEvaluator::new(evaluator))
            });
            cpu_definition.with_prepared_graph_builder(preparer)
        } else {
            cpu_definition.with_graph_builder(Arc::new(|_, _, graph| {
                graph.append_unary(EffectRenderOp::Vignette { intensity: 0.25, feather: 0.5 });
                Ok(())
            }))
        };
        register_effect_definition(cpu_definition).expect("register CPU lifetime definition");
        register_effect_definition(
            EffectDefinition::new(
                gpu_type.key(),
                "GPU lifetime stage",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::GPU_F32,
                ..EffectExecutionContract::IDENTITY
            })
            .with_graph_builder(Arc::new(|_, _, graph| {
                graph.append_unary(EffectRenderOp::Vignette { intensity: 0.1, feather: 0.75 });
                Ok(())
            })),
        )
        .expect("register GPU lifetime definition");

        PreparedEffectProgram::prepare(
            &[EffectNode::new(cpu_type), EffectNode::new(gpu_type)],
            &[],
            WorkingColorSpace::LinearRec2020,
        )
        .expect("prepare lifetime partition")
        .evaluate(TimelineTime::ZERO)
        .expect("compile lifetime partition")
    }

    #[test]
    fn current_frame_heterogeneous_planner_rejects_unowned_continuity_resources() {
        let environment = test_environment();
        let extent = EffectFrameExtent::new(4, 4);

        for lifetime in [
            EffectResourceLifetime::Frame,
            EffectResourceLifetime::PreparedProgram,
        ] {
            let graph = lifetime_partition_graph(lifetime);
            let plan = plan_effect_graph_value_execution(&graph, &environment, request(extent))
                .expect("frame/prepared-program resources have an explicit owner");
            let semantic_steps = plan
                .steps()
                .iter()
                .filter(|step| !matches!(step, EffectGraphExecutionStep::Release { .. }))
                .collect::<Vec<_>>();
            assert!(matches!(
                semantic_steps.as_slice(),
                [
                    EffectGraphExecutionStep::Dispatch {
                        backend: EffectProcessingBackend::Cpu,
                        ..
                    },
                    EffectGraphExecutionStep::Transfer { .. },
                    EffectGraphExecutionStep::Dispatch {
                        backend: EffectProcessingBackend::Gpu,
                        ..
                    }
                ]
            ));
        }

        let graph = lifetime_partition_graph(EffectResourceLifetime::ContinuitySession);
        assert_eq!(
            plan_effect_graph_value_execution(&graph, &environment, request(extent)),
            Err(EffectGraphExecutionPlanError::ContinuityResourceUnsupported)
        );
    }

    #[test]
    fn cpu_only_graph_finishes_with_its_exact_output_upload() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::GaussianBlur { radius: 1.0 });
        let compiled = compile_reference_render_graph(builder.finish()).expect("CPU-only graph");
        let extent = EffectFrameExtent::new(3, 2);
        let work = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&compiled),
            &test_environment(),
            request(extent),
        )
        .expect("a complete CPU graph needs an upload, not a synthetic GPU effect");
        assert_eq!(work.cpu_nodes().len(), 1);
        assert!(work.gpu_suffix().node_ids().is_empty());
        assert!(work.gpu_suffix().steps().is_empty());
        assert_eq!(
            work.gpu_suffix().input_materializations(),
            [work.plan().output_materialization()]
        );
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
            [
                mondrian_core::Rational::new(1, 2),
                mondrian_core::Rational::new(2, 3),
            ],
        )
        .unwrap();
        let input = vec![
            [-0.5, 2.0, 0.25, 0.0],
            [0.2, 0.3, 0.4, 0.25],
            [0.4, 0.5, 0.6, 0.5],
            [0.6, 0.7, 0.8, 0.75],
            [0.8, 0.9, 1.0, 1.0],
            [3.0, -0.2, 0.8, 1.0],
        ];
        let mut expected = input.clone();
        assert!(apply_render_op_f32(
            &mut expected,
            extent.width(),
            extent.height(),
            &EffectRenderOp::GaussianBlur { radius: 1.0 },
            19,
        ));
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(8 * 1024 * 1024));
        session.bind_generation(7);
        let completion = work
            .execute_cpu_prefix_uncancelled(
                &mut session,
                7,
                crate::EffectFloatFrameView::new(
                    extent,
                    request(extent).input_residency().format().exact_format().expect("exact input"),
                    sampling,
                    &input,
                ),
                19,
                WorkingColorSpace::LinearRec2020,
            )
            .expect("complete CPU output remains pending until its real upload completes");
        assert_eq!(completion.evidence().sampling(), sampling);
        assert_eq!(
            completion.boundary_values()[0].cpu_frame().unwrap().sampling(),
            sampling
        );
        assert_eq!(completion.boundary_values().len(), 1);
        assert_eq!(
            completion.boundary_values()[0].cpu_frame().unwrap().pixels(),
            expected
        );
        let transfer = completion.evidence().transfers()[0];
        assert_eq!(
            transfer.gpu_materialization(),
            work.plan().output_materialization()
        );
        assert_eq!(
            transfer.pending_gpu_input_token(),
            completion.evidence().pending_output_token()
        );
        assert_ne!(
            transfer.completed_cpu_token(),
            completion.evidence().pending_output_token()
        );
        assert_eq!(work.plan().transfer_bytes(), 3 * 2 * 16);
    }

    #[test]
    fn plans_and_executes_real_cpu_blur_to_gpu_point_tail() {
        let compiled = tracer_graph();
        assert_eq!(compiled.stage_bindings().len(), 3);
        let environment = test_environment();
        let extent = EffectFrameExtent::new(3, 2);
        let work = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&compiled),
            &environment,
            request(extent),
        )
        .expect("prepared heterogeneous work");

        assert_eq!(work.plan().frame_extent(), extent);
        assert_eq!(work.cpu_nodes().len(), 1);
        assert_eq!(work.gpu_suffix().node_ids().len(), 2);
        assert_eq!(
            work.plan()
                .materialization(work.gpu_suffix().input_materializations()[0])
                .expect("GPU input materialization")
                .value(),
            work.cpu_nodes()[0]
        );
        let expected_working_bytes = 192 + 2 * crate::EffectProcessorFeedbackBatch::storage_bytes();
        assert_eq!(work.cpu_required_working_bytes(), expected_working_bytes);
        assert_eq!(
            match &work.gpu_suffix().steps()[0] {
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::PointChain { plan, .. },
                ) => plan.operations().len(),
                _ => 0,
            },
            2,
            "BasicCorrection and Grain form the exact GPU tail"
        );
        let semantic_steps = work
            .plan()
            .steps()
            .iter()
            .filter(|step| !matches!(step, EffectGraphExecutionStep::Release { .. }))
            .cloned()
            .collect::<Vec<_>>();
        assert!(matches!(
            semantic_steps.as_slice(),
            [
                EffectGraphExecutionStep::Dispatch {
                    backend: EffectProcessingBackend::Cpu,
                    precision: EffectWorkingPrecision::Float32,
                    ..
                },
                EffectGraphExecutionStep::Transfer { .. },
                EffectGraphExecutionStep::Dispatch {
                    backend: EffectProcessingBackend::Gpu,
                    precision: EffectWorkingPrecision::Float32,
                    ..
                },
                EffectGraphExecutionStep::Dispatch {
                    backend: EffectProcessingBackend::Gpu,
                    precision: EffectWorkingPrecision::Float32,
                    ..
                }
            ]
        ));

        let input = vec![
            [0.0, 0.1, 0.2, 1.0],
            [0.2, 0.3, 0.4, 1.0],
            [0.4, 0.5, 0.6, 1.0],
            [0.6, 0.7, 0.8, 1.0],
            [0.8, 0.9, 1.0, 1.0],
            [1.0, 0.9, 0.8, 1.0],
        ];
        let blur_node = compiled.graph().node(work.cpu_nodes()[0]).expect("blur node");
        let blur_op = match &blur_node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. } => op,
            _ => panic!("expected unary blur"),
        };
        let mut reference = input.clone();
        assert!(apply_render_op_f32(
            &mut reference,
            extent.width(),
            extent.height(),
            blur_op,
            19,
        ));

        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(
            expected_working_bytes,
        ));
        session.bind_generation(7);
        let completion = work
            .execute_cpu_prefix_uncancelled(
                &mut session,
                7,
                crate::EffectFloatFrameView::new(
                    extent,
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                19,
                WorkingColorSpace::LinearRec2020,
            )
            .expect("CPU prefix");
        assert_eq!(
            completion.boundary_values()[0].cpu_frame().unwrap().pixels(),
            reference
        );
        assert_eq!(completion.execution_plan(), work.plan());
        let transfer = completion.evidence().transfers()[0];
        assert_ne!(
            transfer.completed_cpu_token(),
            transfer.pending_gpu_input_token()
        );
        assert_eq!(
            completion.evidence().graph_fingerprint(),
            compiled.semantic_fingerprint()
        );
        assert_eq!(
            completion.evidence().working_color_space(),
            WorkingColorSpace::LinearRec2020
        );

        let mut undersized_session = EffectExecutionSession::new(
            EffectExecutionSessionConfig::uncached(expected_working_bytes - 1),
        );
        undersized_session.bind_generation(7);
        assert!(matches!(
            work.execute_cpu_prefix_uncancelled(
                &mut undersized_session,
                7,
                crate::EffectFloatFrameView::new(
                    extent,
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage
                    ), mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input
                ),
                19,
                WorkingColorSpace::LinearRec2020
            ),
            Err(
                PreparedHeterogeneousEffectWorkError::WorkingBudgetExceeded {
                    required,
                    limit
                }
            ) if required == expected_working_bytes && limit == expected_working_bytes - 1
        ));
    }

    #[test]
    fn spatial_dispatch_only_constrains_the_executable_cpu_to_gpu_partition() {
        let mut builder = EffectGraphBuilderState::new();
        let first = builder.add_unary_from(
            builder.source(),
            EffectRenderOp::Vignette { intensity: 0.25, feather: 0.5 },
        );
        let spatial = builder.add_unary_from(first, EffectRenderOp::Sharpen { amount: 0.75 });
        let last = builder.add_unary_from(spatial, EffectRenderOp::Grain { amount: 0.2 });
        builder.set_current_output(last);
        let compiled = compile_reference_render_graph(builder.finish()).unwrap();
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
        assert_eq!(pipeline.spatial_stage_count(), 1);
        let environment = test_environment();
        let request = request(EffectFrameExtent::new(8, 8));
        let full = compiled.plan_heterogeneous_execution(&environment, request).unwrap();
        assert!(full.steps().iter().any(|step| matches!(step,
            EffectGraphExecutionStep::Dispatch { node, backend: EffectProcessingBackend::Gpu, .. } if *node == spatial
        )));
        let work =
            PreparedHeterogeneousEffectWork::prepare(compiled, &environment, request).unwrap();
        assert_eq!(work.cpu_nodes(), [first, spatial]);
        assert_eq!(work.gpu_suffix().node_ids(), [last]);
    }

    #[test]
    fn working_budget_keeps_sharpen_original_and_horizontal_plane_alive() {
        let mut sharpen = EffectNode::with_defaults(EffectType::Sharpen);
        sharpen
            .set_static_value_by_parameter(
                &EffectType::Sharpen
                    .parameter_id("amount")
                    .expect("built-in sharpen amount parameter"),
                PropertyValue::Float(0.75),
            )
            .expect("enable Sharpen tracer operation");
        let mut grain = EffectNode::with_defaults(EffectType::Grain);
        // Frozen legacy amount-only Grain for the GPU/scratch tracer budget.
        grain.properties = crate::effect::legacy_grain_properties();
        grain
            .set_static_value_by_parameter(
                &EffectType::Grain
                    .parameter_id("amount")
                    .expect("built-in grain amount parameter"),
                PropertyValue::Float(0.2),
            )
            .expect("enable Grain tracer operation");
        let effects = [sharpen, grain];
        let compiled =
            PreparedEffectProgram::prepare(&effects, &[], WorkingColorSpace::LinearRec2020)
                .expect("prepared sharpen tracer effects")
                .evaluate(TimelineTime::ZERO)
                .expect("compiled sharpen tracer graph");
        let extent = EffectFrameExtent::new(3, 2);
        let work = PreparedHeterogeneousEffectWork::prepare(
            compiled,
            &test_environment(),
            request(extent),
        )
        .expect("prepared heterogeneous sharpen work");

        assert_eq!(work.cpu_nodes().len(), 1);
        assert_eq!(
            work.cpu_required_working_bytes(),
            192 + 2 * crate::EffectProcessorFeedbackBatch::storage_bytes()
        );
    }

    #[test]
    fn cpu_prefix_stop_never_returns_partial_pixels_or_completion_token() {
        let extent = EffectFrameExtent::new(32, 16);
        let work = PreparedHeterogeneousEffectWork::prepare(
            tracer_graph(),
            &test_environment(),
            request(extent),
        )
        .expect("prepared heterogeneous work");
        let input = vec![
            [0.25, 0.5, 0.75, 1.0];
            usize::try_from(extent.width()).expect("width")
                * usize::try_from(extent.height()).expect("height")
        ];
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(8 * 1024 * 1024));
        session.bind_generation(41);

        let immediate = work
            .execute_cpu_prefix_with_checkpoint(
                &mut session,
                41,
                crate::EffectFloatFrameView::new(
                    extent,
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                3,
                WorkingColorSpace::LinearRec2020,
                || Some(HeterogeneousCpuExecutionStopReason::Canceled),
            )
            .expect_err("canceled work cannot publish completion");
        assert!(matches!(
            immediate,
            PreparedHeterogeneousEffectWorkError::ExecutionStopped {
                generation: 41,
                reason: HeterogeneousCpuExecutionStopReason::Canceled
            }
        ));

        let mut checkpoints = 0_u32;
        let expired = work
            .execute_cpu_prefix_with_checkpoint(
                &mut session,
                41,
                crate::EffectFloatFrameView::new(
                    extent,
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                3,
                WorkingColorSpace::LinearRec2020,
                || {
                    checkpoints = checkpoints.saturating_add(1);
                    (checkpoints >= 10)
                        .then_some(HeterogeneousCpuExecutionStopReason::DeadlineExpired)
                },
            )
            .expect_err("expired kernel cannot publish completion");
        assert!(matches!(
            expired,
            PreparedHeterogeneousEffectWorkError::ExecutionStopped {
                generation: 41,
                reason: HeterogeneousCpuExecutionStopReason::DeadlineExpired
            }
        ));
        assert!(
            checkpoints >= 10,
            "the fixed kernel cadence must observe the injected stop"
        );
    }

    #[test]
    fn fanout_reuses_one_uploaded_materialization_and_releases_after_last_use() {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        // Exercise an actual CPU-only producer in the general cost planner.
        let producer = builder.add_unary_from(source, crate::graph::cpu_only_test_processor());
        let correction = builder.add_unary_from(
            producer,
            EffectRenderOp::ColorAdjust {
                exposure: 0.25,
                contrast: 1.1,
                saturation: 0.9,
                working_color_space: WorkingColorSpace::LinearRec2020,
            },
        );
        let grain = builder.add_unary_from(producer, EffectRenderOp::Grain { amount: 0.2 });
        let output = builder.add_blend(correction, grain, BlendMode::Normal, 0.5);
        builder.set_current_output(output);
        let compiled = compile_reference_render_graph(builder.finish()).expect("fanout graph");
        let environment = test_environment();
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let plan = plan_effect_graph_value_execution(
            &compiled,
            &environment,
            EffectGraphExecutionRequest::new(
                EffectFrameExtent::new(16, 9),
                EffectValueResidency::new(CPU_LANE, format),
                EffectValueResidency::new(CPU_LANE, format),
                generous_budget(),
            ),
        )
        .expect("fanout plan");
        let producer_uploads = plan
            .steps()
            .iter()
            .filter(|step| {
                matches!(
                    step,
                    EffectGraphExecutionStep::Transfer {
                        value,
                        from,
                        to,
                        ..
                    } if *value == producer
                        && from.lane() == CPU_LANE
                        && to.lane() == GPU_LANE
                )
            })
            .count();
        assert_eq!(producer_uploads, 1, "both GPU branches share one upload");

        let upload_output = plan
            .steps()
            .iter()
            .find_map(|step| match step {
                EffectGraphExecutionStep::Transfer { value, output, to, .. }
                    if *value == producer && to.lane() == GPU_LANE =>
                {
                    Some(*output)
                }
                _ => None,
            })
            .expect("uploaded blur materialization");
        let consuming_dispatches = plan
            .steps()
            .iter()
            .filter(|step| {
                matches!(
                    step,
                    EffectGraphExecutionStep::Dispatch { inputs, .. }
                        if inputs.contains(&upload_output)
                )
            })
            .count();
        assert_eq!(consuming_dispatches, 2);
        let (release_index, release_after) = plan
            .steps()
            .iter()
            .enumerate()
            .find_map(|(index, step)| match step {
                EffectGraphExecutionStep::Release { materialization, after }
                    if *materialization == upload_output =>
                {
                    Some((index, *after))
                }
                _ => None,
            })
            .expect("last-use release");
        let (final_consumer_index, final_consumer_signal) = plan
            .steps()
            .iter()
            .enumerate()
            .filter_map(|(index, step)| match step {
                EffectGraphExecutionStep::Dispatch { inputs, signal, .. }
                    if inputs.contains(&upload_output) =>
                {
                    Some((index, *signal))
                }
                _ => None,
            })
            .max_by_key(|(index, _)| *index)
            .expect("fanout consumers");
        assert_eq!(release_index, final_consumer_index + 1);
        assert_eq!(release_after, final_consumer_signal);
    }

    #[test]
    fn planning_is_deterministic_and_budget_failures_are_typed() {
        let compiled = tracer_graph();
        let environment = test_environment();
        let request = request(EffectFrameExtent::new(64, 36));
        let first =
            plan_effect_graph_value_execution(&compiled, &environment, request).expect("first");
        let second =
            plan_effect_graph_value_execution(&compiled, &environment, request).expect("second");
        assert_eq!(first, second);

        let tiny = EffectGraphExecutionRequest::new(
            request.frame_extent,
            request.input_residency,
            request.output_residency,
            EffectGraphExecutionBudget::new(1, 1, 1, 1, 1),
        );
        assert!(matches!(
            plan_effect_graph_value_execution(&compiled, &environment, tiny),
            Err(EffectGraphExecutionPlanError::BudgetExceeded { .. })
        ));
    }

    #[test]
    fn declared_multi_hop_transfer_path_preserves_value_and_token_order() {
        let compiled = compile_reference_render_graph(crate::EffectRenderGraph::identity())
            .expect("identity graph");
        let environment = EffectExecutionEnvironment::new(
            Arc::from([
                EffectExecutionLane::new(
                    CPU_LANE,
                    EffectProcessingBackend::Cpu,
                    crate::EffectWorkingPrecisions::NORMALIZED_U8
                        .union(crate::EffectWorkingPrecisions::FLOAT32),
                    1,
                ),
                EffectExecutionLane::new(
                    GPU_LANE,
                    EffectProcessingBackend::Gpu,
                    crate::EffectWorkingPrecisions::FLOAT32,
                    1,
                ),
            ]),
            Arc::from([
                EffectExecutionTransfer::new(
                    CPU_LANE,
                    EffectWorkingPrecision::NormalizedU8,
                    CPU_LANE,
                    EffectWorkingPrecision::Float32,
                    2,
                ),
                EffectExecutionTransfer::new(
                    CPU_LANE,
                    EffectWorkingPrecision::Float32,
                    GPU_LANE,
                    EffectWorkingPrecision::Float32,
                    3,
                ),
            ]),
        )
        .expect("multi-hop environment");
        let input_format = EffectValueFormat::new(
            EffectWorkingPrecision::NormalizedU8,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let output_format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let plan = plan_effect_graph_value_execution(
            &compiled,
            &environment,
            EffectGraphExecutionRequest::new(
                EffectFrameExtent::new(4, 4),
                EffectValueResidency::new(CPU_LANE, input_format),
                EffectValueResidency::new(GPU_LANE, output_format),
                generous_budget(),
            ),
        )
        .expect("multi-hop plan");
        let transfers = plan
            .steps()
            .iter()
            .filter_map(|step| match step {
                EffectGraphExecutionStep::Transfer { from, to, wait, signal, .. } => {
                    Some((*from, *to, *wait, *signal))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(transfers.len(), 2);
        assert_eq!(
            (
                transfers[0].0.format().precision(),
                transfers[0].1.format().precision(),
                transfers[1].0.format().precision(),
                transfers[1].1.format().precision(),
            ),
            (
                EffectWorkingPrecision::NormalizedU8,
                EffectWorkingPrecision::Float32,
                EffectWorkingPrecision::Float32,
                EffectWorkingPrecision::Float32,
            )
        );
        assert_eq!(transfers[0].3, transfers[1].2);
        assert_eq!(
            plan.materialization(plan.output_materialization())
                .expect("output materialization")
                .completion(),
            transfers[1].3
        );
    }

    #[test]
    fn device_materialization_peak_is_not_inferred_from_mixed_precision_bytes() {
        let compiled = compile_reference_render_graph(crate::EffectRenderGraph::identity())
            .expect("identity graph");
        let environment = EffectExecutionEnvironment::new(
            Arc::from([EffectExecutionLane::new(
                GPU_LANE,
                EffectProcessingBackend::Gpu,
                crate::EffectWorkingPrecisions::NORMALIZED_U8
                    .union(crate::EffectWorkingPrecisions::FLOAT16),
                1,
            )]),
            Arc::from([EffectExecutionTransfer::new(
                GPU_LANE,
                EffectWorkingPrecision::NormalizedU8,
                GPU_LANE,
                EffectWorkingPrecision::Float16,
                1,
            )]),
        )
        .expect("mixed-precision device environment");
        let extent = EffectFrameExtent::new(4, 4);
        let input = EffectValueFormat::new(
            EffectWorkingPrecision::NormalizedU8,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let output = EffectValueFormat::new(
            EffectWorkingPrecision::Float16,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let plan = plan_effect_graph_value_execution(
            &compiled,
            &environment,
            EffectGraphExecutionRequest::new(
                extent,
                EffectValueResidency::new(GPU_LANE, input),
                EffectValueResidency::new(GPU_LANE, output),
                generous_budget(),
            ),
        )
        .expect("mixed-precision device plan");

        assert_eq!(plan.peak_device_materializations(), 2);
        assert_eq!(plan.peak_device_bytes(), 4_u64 * 4 * (4 + 8));
        assert!(
            plan.peak_device_bytes() < 4_u64 * 4 * 16,
            "a byte-derived RGBA32F count would under-estimate two live textures"
        );
    }

    #[test]
    fn missing_transfer_and_frame_byte_overflow_fail_closed() {
        let compiled = tracer_graph();
        let no_transfer = EffectExecutionEnvironment::new(
            test_environment().lanes().to_vec(),
            Arc::<[EffectExecutionTransfer]>::from([]),
        )
        .expect("valid disconnected environment");
        assert!(matches!(
            plan_effect_graph_value_execution(
                &compiled,
                &no_transfer,
                request(EffectFrameExtent::new(8, 8)),
            ),
            Err(EffectGraphExecutionPlanError::NoValueRoute { .. })
                | Err(EffectGraphExecutionPlanError::NoOutputRoute { .. })
        ));
        assert!(matches!(
            plan_effect_graph_value_execution(
                &compiled,
                &test_environment(),
                request(EffectFrameExtent::new(u32::MAX, u32::MAX)),
            ),
            Err(EffectGraphExecutionPlanError::ArithmeticOverflow)
        ));
    }

    #[test]
    fn executes_cpu_f32_fanout_join_before_fused_gpu_tail() {
        let compiled = cpu_dag_to_gpu_tail_graph();
        let extent = EffectFrameExtent::new(2, 2);
        let work = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&compiled),
            &test_environment(),
            request(extent),
        )
        .expect("prepare CPU DAG route");
        assert_eq!(work.cpu_nodes().len(), 3);
        assert_eq!(work.gpu_suffix().node_ids().len(), 1);
        assert!(matches!(
            compiled.graph().node(work.cpu_nodes()[2]).map(|node| &node.kind),
            Some(EffectGraphNodeKind::Blend { .. })
        ));
        assert_eq!(
            work.cpu_required_working_bytes(),
            2 * 2 * 2 * std::mem::size_of::<[f32; 4]>()
                + 2 * crate::EffectProcessorFeedbackBatch::storage_bytes(),
            "the shared source is cloned once for fan-out and joins back to one transfer value"
        );

        let input = vec![
            [0.05, 0.15, 0.25, 1.0],
            [0.25, 0.35, 0.45, 1.0],
            [0.45, 0.55, 0.65, 1.0],
            [0.65, 0.75, 0.85, 1.0],
        ];
        let mut left = input.clone();
        let mut right = input.clone();
        let left_op = match &compiled.graph().node(work.cpu_nodes()[0]).expect("left CPU node").kind
        {
            EffectGraphNodeKind::UnaryEffect { op, .. } => op,
            _ => panic!("expected left unary node"),
        };
        let right_op =
            match &compiled.graph().node(work.cpu_nodes()[1]).expect("right CPU node").kind {
                EffectGraphNodeKind::UnaryEffect { op, .. } => op,
                _ => panic!("expected right unary node"),
            };
        assert!(apply_render_op_f32(
            &mut left,
            extent.width(),
            extent.height(),
            left_op,
            23,
        ));
        assert!(apply_render_op_f32(
            &mut right,
            extent.width(),
            extent.height(),
            right_op,
            23,
        ));
        let expected = left
            .iter()
            .zip(&right)
            .map(|(base, overlay)| {
                crate::adjustment::blend_rgba_f32_pixel(*base, *overlay, 0.35, BlendMode::Screen)
            })
            .collect::<Vec<_>>();

        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(1024 * 1024));
        session.bind_generation(11);
        let completion = work
            .execute_cpu_prefix_uncancelled(
                &mut session,
                11,
                crate::EffectFloatFrameView::new(
                    extent,
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                23,
                WorkingColorSpace::LinearRec2020,
            )
            .expect("execute CPU DAG prefix");
        assert_eq!(
            completion.boundary_values()[0].cpu_frame().unwrap().pixels(),
            expected
        );
        assert_eq!(
            completion.evidence().completed_cpu_nodes(),
            work.cpu_nodes()
        );
        assert_eq!(
            completion
                .execution_plan()
                .materialization(completion.gpu_suffix().input_materializations()[0])
                .expect("GPU input materialization")
                .value(),
            work.cpu_nodes()[2],
            "the upload consumes the joined CPU graph value"
        );
    }

    #[test]
    fn cpu_prefix_observes_original_deadline_without_a_custom_processor() {
        let extent = EffectFrameExtent::new(4, 3);
        let work = PreparedHeterogeneousEffectWork::prepare(
            mask_source_to_gpu_tail_graph(),
            &test_environment(),
            request(extent),
        )
        .unwrap();
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(1024 * 1024));
        session.bind_generation(71);
        session.bind_processor_observation(crate::EffectProcessorObservation {
            sink: None,
            deadline: Some(std::time::Instant::now()),
        });
        let pixels = [[0.2, 0.4, 0.6, 0.8]; 12];
        let input = crate::EffectFloatFrameView::new(
            extent,
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        let result = work.execute_cpu_prefix_uncancelled(
            &mut session,
            71,
            input,
            5,
            WorkingColorSpace::LinearRec2020,
        );
        assert!(
            matches!(
                result,
                Err(PreparedHeterogeneousEffectWorkError::ExecutionStopped {
                    generation: 71,
                    reason: HeterogeneousCpuExecutionStopReason::DeadlineExpired,
                })
            ),
            "a CPU-only prefix must not bypass its original task deadline: {result:?}"
        );
        assert_eq!(session.diagnostics().generation, Some(71));
    }

    #[test]
    fn executes_cancellable_mask_source_in_cpu_dag_before_gpu_tail() {
        let extent = EffectFrameExtent::new(4, 3);
        let work = PreparedHeterogeneousEffectWork::prepare(
            mask_source_to_gpu_tail_graph(),
            &test_environment(),
            request(extent),
        )
        .expect("prepare CPU Mask route");
        assert_eq!(work.cpu_nodes().len(), 2);
        assert_eq!(work.gpu_suffix().node_ids().len(), 1);
        assert!(
            work.cpu_required_working_bytes() > 2 * 4 * 3 * std::mem::size_of::<[f32; 4]>(),
            "the working contract includes prepared Mask geometry and row scratch"
        );

        let input = vec![[0.2, 0.4, 0.6, 0.8]; 12];
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(1024 * 1024));
        session.bind_generation(71);
        let completion = work
            .execute_cpu_prefix_uncancelled(
                &mut session,
                71,
                crate::EffectFloatFrameView::new(
                    extent,
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                5,
                WorkingColorSpace::LinearRec2020,
            )
            .expect("execute CPU Mask route");
        for pixel in completion.boundary_values()[0].cpu_frame().unwrap().pixels() {
            assert_eq!(pixel[0..3], input[0][0..3]);
            assert!((pixel[3] - 0.4).abs() <= f32::EPSILON);
        }

        let mut checkpoints = 0_u32;
        let stopped = work
            .execute_cpu_prefix_with_checkpoint(
                &mut session,
                71,
                crate::EffectFloatFrameView::new(
                    extent,
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                5,
                WorkingColorSpace::LinearRec2020,
                || {
                    checkpoints = checkpoints.saturating_add(1);
                    (checkpoints == 8)
                        .then_some(HeterogeneousCpuExecutionStopReason::DeadlineExpired)
                },
            )
            .expect_err("Mask preparation/raster cancellation cannot publish completion");
        assert!(matches!(
            stopped,
            PreparedHeterogeneousEffectWorkError::ExecutionStopped {
                generation: 71,
                reason: HeterogeneousCpuExecutionStopReason::DeadlineExpired,
            }
        ));
        assert_eq!(checkpoints, 8);
    }

    #[test]
    fn prepares_cpu_mask_source_as_alpha_frontier_for_gpu_mask() {
        let extent = EffectFrameExtent::new(4, 3);
        let work = PreparedHeterogeneousEffectWork::prepare(
            cpu_mask_source_to_gpu_mask_graph(true, MaskOp::Difference),
            &test_environment(),
            request(extent),
        )
        .expect("prepare CPU MaskSource to GPU Mask route");
        assert_eq!(work.cpu_nodes().len(), 2);
        assert_eq!(work.gpu_suffix().node_ids().len(), 1);
        assert!(matches!(
            work.gpu_suffix().steps().iter().find_map(|step| match step {
                PreparedHeterogeneousGpuStep::Dispatch(dispatch) => Some(dispatch),
                PreparedHeterogeneousGpuStep::Release { .. } => None,
            }),
            Some(PreparedHeterogeneousGpuDispatch::Mask {
                invert: true,
                mask_op: MaskOp::Difference,
                ..
            })
        ));

        let input = vec![[0.2, 0.4, 0.6, 0.8]; 12];
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(1024 * 1024));
        session.bind_generation(73);
        let completion = work
            .execute_cpu_prefix_uncancelled(
                &mut session,
                73,
                crate::EffectFloatFrameView::new(
                    extent,
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                5,
                WorkingColorSpace::LinearRec2020,
            )
            .expect("execute CPU MaskSource frontier");
        let formats = completion
            .evidence()
            .transfers()
            .iter()
            .map(|transfer| transfer.format())
            .collect::<HashSet<_>>();
        assert_eq!(
            formats,
            HashSet::from([
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage
                ),
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::AlphaMask,
                    mondrian_core::ColorFrameAlpha::StraightCoverage
                ),
            ])
        );
        assert_eq!(completion.boundary_values().len(), 2);
        assert_eq!(
            work.cpu_frontier_retained_bytes(),
            2 * 4 * 3 * 16
                + u64::try_from(crate::EffectProcessorFeedbackBatch::storage_bytes())
                    .expect("feedback storage fits retained-byte domain")
        );

        let parameter_variant = PreparedHeterogeneousEffectWork::prepare(
            cpu_mask_source_to_gpu_mask_graph(false, MaskOp::Add),
            &test_environment(),
            request(extent),
        )
        .expect("prepare parameter variant of the same GPU Mask route");
        assert_eq!(
            work.shape_identity(),
            parameter_variant.shape_identity(),
            "frame-varying Mask parameters must not fork the executable route shape"
        );
    }

    #[test]
    fn cpu_dag_fanout_copy_observes_bounded_stop_checkpoints() {
        let source = vec![[0.25, 0.5, 0.75, 1.0]; 8_193];
        let mut checkpoints = 0_u32;
        let source_view = crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(8_193, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &source,
        );
        let result = copy_cpu_pixels_controlled(source_view, &mut || {
            checkpoints = checkpoints.saturating_add(1);
            if checkpoints == 2 {
                Err(PreparedHeterogeneousEffectWorkError::ExecutionStopped {
                    generation: 31,
                    reason: HeterogeneousCpuExecutionStopReason::DeadlineExpired,
                })
            } else {
                Ok(())
            }
        });
        assert!(matches!(
            result,
            Err(PreparedHeterogeneousEffectWorkError::ExecutionStopped {
                generation: 31,
                reason: HeterogeneousCpuExecutionStopReason::DeadlineExpired,
            })
        ));
        assert_eq!(checkpoints, 2);
    }

    #[test]
    fn prepares_gpu_fanout_join_suffix_from_the_unique_value_plan() {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let first = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let left = builder.add_unary_from(
            first,
            EffectRenderOp::ColorAdjust {
                exposure: 0.0,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: WorkingColorSpace::LinearRec2020,
            },
        );
        let right = builder.add_unary_from(first, EffectRenderOp::Grain { amount: 0.1 });
        let output = builder.add_blend(left, right, BlendMode::Screen, 0.5);
        builder.set_current_output(output);
        let compiled = compile_reference_render_graph(builder.finish()).expect("DAG graph");
        let work = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&compiled),
            &test_environment(),
            request(EffectFrameExtent::new(8, 8)),
        )
        .expect("GPU DAG suffix");
        assert_eq!(work.cpu_nodes(), [first]);
        assert_eq!(work.gpu_suffix().node_ids(), [left, right, output]);
        let dispatches = work
            .gpu_suffix()
            .steps()
            .iter()
            .filter_map(|step| match step {
                PreparedHeterogeneousGpuStep::Dispatch(dispatch) => Some(dispatch),
                PreparedHeterogeneousGpuStep::Release { .. } => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(dispatches.len(), 3);
        assert!(matches!(
            dispatches.as_slice(),
            [
                PreparedHeterogeneousGpuDispatch::PointChain { nodes: left_nodes, .. },
                PreparedHeterogeneousGpuDispatch::PointChain { nodes: right_nodes, .. },
                PreparedHeterogeneousGpuDispatch::Blend {
                    node: blend,
                    blend_mode: BlendMode::Screen,
                    ..
                },
            ] if left_nodes.as_ref() == [left]
                && right_nodes.as_ref() == [right]
                && *blend == output
        ));
        let releases = work
            .gpu_suffix()
            .steps()
            .iter()
            .filter(|step| matches!(step, PreparedHeterogeneousGpuStep::Release { .. }))
            .count();
        assert_eq!(
            releases, 3,
            "upload and both branch outputs retire exactly once"
        );
        assert_eq!(
            work.gpu_suffix().output_materialization(),
            work.plan().output_materialization()
        );
    }

    #[test]
    fn prepares_ordered_gpu_multi_input_join_without_parallel_semantic_ir() {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let first = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let left = builder.add_unary_from(
            first,
            EffectRenderOp::ColorAdjust {
                exposure: 0.2,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: WorkingColorSpace::LinearRec2020,
            },
        );
        let middle = builder.add_unary_from(first, EffectRenderOp::Grain { amount: 0.1 });
        let right = builder.add_unary_from(
            first,
            EffectRenderOp::ColorAdjust {
                exposure: -0.15,
                contrast: 1.1,
                saturation: 0.9,
                working_color_space: WorkingColorSpace::LinearRec2020,
            },
        );
        let output = builder.add_multi_input(vec![left, middle, right], BlendMode::SoftLight, 0.35);
        builder.set_current_output(output);
        let compiled = compile_reference_render_graph(builder.finish()).expect("MultiInput graph");
        let work = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&compiled),
            &test_environment(),
            request(EffectFrameExtent::new(8, 8)),
        )
        .expect("GPU MultiInput suffix");

        assert_eq!(work.cpu_nodes(), [first]);
        assert_eq!(work.gpu_suffix().node_ids(), [left, middle, right, output]);
        let dispatches = work
            .gpu_suffix()
            .steps()
            .iter()
            .filter_map(|step| match step {
                PreparedHeterogeneousGpuStep::Dispatch(dispatch) => Some(dispatch),
                PreparedHeterogeneousGpuStep::Release { .. } => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(dispatches.len(), 4);
        assert!(matches!(
            dispatches.last(),
            Some(PreparedHeterogeneousGpuDispatch::MultiInput {
                node,
                inputs,
                waits,
                blend_mode: BlendMode::SoftLight,
                opacity,
                ..
            }) if *node == output
                && inputs.len() == 3
                && waits.len() == inputs.len()
                && opacity.to_bits() == 0.35_f32.to_bits()
        ));
        assert_eq!(
            work.gpu_suffix()
                .steps()
                .iter()
                .filter(|step| matches!(step, PreparedHeterogeneousGpuStep::Release { .. }))
                .count(),
            4,
            "upload and all three ordered inputs retire exactly once"
        );
    }

    #[test]
    fn gpu_frontier_keeps_the_cpu_copy_when_the_producer_has_a_cpu_reader() {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let blurred = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let sharpened = builder.add_unary_from(blurred, EffectRenderOp::Sharpen { amount: 0.4 });
        let output = builder.add_blend(blurred, sharpened, BlendMode::Screen, 0.6);
        builder.set_current_output(output);
        let compiled = compile_reference_render_graph(builder.finish()).unwrap();
        let work = PreparedHeterogeneousEffectWork::prepare(
            compiled,
            &test_environment(),
            request(EffectFrameExtent::new(8, 8)),
        )
        .unwrap();
        assert_eq!(work.cpu_nodes(), [blurred, sharpened]);
        assert_eq!(work.gpu_suffix().input_materializations().len(), 2);
        assert!(work.exclusive_gpu_transfer(blurred).is_none());
        let transfer = work.exclusive_gpu_transfer(sharpened).expect("GPU-only consumer");
        assert!(work
            .gpu_suffix()
            .input_materializations()
            .contains(&transfer.gpu_materialization()));
        assert!(work.exclusive_gpu_transfer(output).is_none());
    }

    #[test]
    fn prepares_two_cpu_frontier_values_for_one_gpu_join() {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let blurred = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let sharpened = builder.add_unary_from(source, EffectRenderOp::Sharpen { amount: 0.4 });
        let output = builder.add_blend(blurred, sharpened, BlendMode::Screen, 0.6);
        builder.set_current_output(output);
        let compiled = compile_reference_render_graph(builder.finish()).expect("frontier graph");
        let work = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&compiled),
            &test_environment(),
            request(EffectFrameExtent::new(8, 8)),
        )
        .expect("two-value CPU frontier");

        assert_eq!(work.cpu_nodes(), [blurred, sharpened]);
        assert_eq!(work.gpu_suffix().node_ids(), [output]);
        assert_eq!(work.gpu_suffix().input_materializations().len(), 2);
        assert!(matches!(
            work.gpu_suffix().steps().first(),
            Some(PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::Blend {
                    node,
                    base,
                    overlay,
                    ..
                }
            )) if *node == output
                && [*base, *overlay] == work.gpu_suffix().input_materializations()
        ));

        let input = vec![[0.2, 0.4, 0.6, 0.8]; 64];
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(8 * 1024 * 1024));
        session.bind_generation(83);
        let completion = work
            .execute_cpu_prefix_uncancelled(
                &mut session,
                83,
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(8, 8),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                31,
                WorkingColorSpace::LinearRec2020,
            )
            .expect("execute two-value CPU frontier");
        assert_eq!(completion.boundary_values().len(), 2);
        assert_eq!(completion.evidence().transfers().len(), 2);
        for (boundary, expected_materialization) in completion
            .boundary_values()
            .iter()
            .zip(work.gpu_suffix().input_materializations())
        {
            assert_eq!(
                boundary.transfer().gpu_materialization(),
                *expected_materialization
            );
            assert_eq!(boundary.cpu_frame().unwrap().pixels().len(), 64);
        }
    }

    #[test]
    fn one_input_multi_input_lowers_to_exact_gpu_materialization_copy() {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let blurred = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let output = builder.add_multi_input(vec![blurred], BlendMode::Normal, 1.0);
        builder.set_current_output(output);
        let compiled = compile_reference_render_graph(builder.finish()).expect("one-input graph");
        let modes = compiled.node_execution_modes(output).expect("compiled node modes");
        assert!(modes.contains(
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::Float32
        ));
        assert!(modes.contains(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        ));
        let work = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&compiled),
            &test_environment(),
            request(EffectFrameExtent::new(8, 8)),
        )
        .expect("GPU identity copy suffix");
        assert_eq!(work.cpu_nodes(), [blurred]);
        assert_eq!(work.gpu_suffix().node_ids(), [output]);
        assert!(matches!(
            work.gpu_suffix().steps().first(),
            Some(PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::Copy { node, .. }
            )) if *node == output
        ));
    }

    #[test]
    fn oversized_linear_gpu_tail_splits_into_admitted_point_dispatches() {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::GaussianBlur { radius: 1.0 });
        for index in 0..=crate::MAX_FUSED_GPU_EFFECT_OPS {
            builder.append_unary(EffectRenderOp::ColorAdjust {
                exposure: index as f32 * 0.01,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: WorkingColorSpace::LinearRec2020,
            });
        }
        let compiled = compile_reference_render_graph(builder.finish()).expect("long GPU tail");
        let work = PreparedHeterogeneousEffectWork::prepare(
            compiled,
            &test_environment(),
            request(EffectFrameExtent::new(8, 8)),
        )
        .expect("split long GPU tail");
        assert_eq!(work.cpu_nodes().len(), 1);
        assert_eq!(
            work.gpu_suffix().node_ids().len(),
            crate::MAX_FUSED_GPU_EFFECT_OPS + 1
        );
        assert_eq!(
            work.gpu_suffix()
                .steps()
                .iter()
                .filter(|step| matches!(step, PreparedHeterogeneousGpuStep::Dispatch(_)))
                .count(),
            crate::MAX_FUSED_GPU_EFFECT_OPS + 1
        );
    }
}

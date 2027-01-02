//! Time-expanded execution projection for finite temporal Effect graphs.
//!
//! The projection references the sole production [`CompiledEffectGraph`] IR.
//! It does not copy Effect semantics: it only addresses graph values by exact
//! evaluation time and records the cross-time edges introduced by finite
//! temporal operations.

use super::*;

mod simulation;

const MAX_TEMPORAL_GRAPH_CONTEXTS: usize = 512;
const MAX_TEMPORAL_EXPANDED_VALUES: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum TemporalValueAddress {
    Source(TimelineTime),
    /// One host-supplied auxiliary raster for an exact evaluation context.
    ///
    /// Two contexts may declare the same compiled slot; they are distinct
    /// values because the raster is sampled at the context's own author time.
    Auxiliary {
        context: usize,
        slot: u32,
    },
    Graph {
        context: usize,
        node_id: EffectGraphNodeId,
    },
}

#[derive(Debug, Clone)]
pub(super) enum TemporalReads {
    /// Complete chronological set of distinct samples. Retiming may
    /// reference two frames on the same side of the output time.
    Motion(Arc<[TemporalValueAddress]>),
    Blend(TemporalValueAddress),
    Neighbors([Option<TemporalValueAddress>; 2]),
    Resample {
        first: TemporalValueAddress,
        following: Option<TemporalValueAddress>,
    },
    /// One exact reference instant, or `None` on the first frame where the
    /// reference offset is zero and the operation is a bit-identical identity.
    Reference(Option<TemporalValueAddress>),
    /// One exact Frame Offset sample address of the stage-entering value. A
    /// zero shift still records the current-input address so the temporal
    /// contract always owns a node and the executor consumes both uses.
    FrameOffsetSample(TemporalValueAddress),
    /// Ordered Auto Correct window slots aligned with `plan.shifts()`.
    ///
    /// `None` is the current input edge (already counted once by the node's
    /// ordinary input use); `Some(address)` is an exact neighbour sample of the
    /// stage-entering value. Slots at or beyond `len` are `None` and unused.
    Window {
        samples: [Option<TemporalValueAddress>; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES],
        len: u8,
    },
}

impl TemporalReads {
    pub(super) fn motion_frames(self, inputs: usize) -> Option<Arc<[TemporalValueAddress]>> {
        let Self::Motion(frames) = self else {
            return None;
        };
        (frames.len() == inputs).then_some(frames)
    }
    pub(super) fn values(&self) -> impl Iterator<Item = TemporalValueAddress> {
        let motion: &[TemporalValueAddress] = if let Self::Motion(values) = self {
            values
        } else {
            &[]
        };
        let slots: [Option<TemporalValueAddress>; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES] =
            match *self {
                Self::Motion(_) => [None; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES],
                Self::Blend(sample) => [Some(sample), None, None, None, None],
                Self::Neighbors([previous, following]) => [previous, following, None, None, None],
                Self::Resample { first, following } => [Some(first), following, None, None, None],
                Self::Reference(reference) => [reference, None, None, None, None],
                Self::FrameOffsetSample(sample) => [Some(sample), None, None, None, None],
                Self::Window { samples, .. } => samples,
            };
        slots.into_iter().flatten().chain(motion.iter().copied())
    }
}

#[derive(Debug, Clone)]
pub(super) struct TemporalGraphContext {
    pub(super) time: TimelineTime,
    pub(super) frame_seed: i64,
    pub(super) graph: Arc<CompiledEffectGraph>,
}

#[derive(Debug, Clone)]
pub(super) struct PreparedTemporalValueProgram {
    contexts: Arc<[TemporalGraphContext]>,
    ordered_values: Arc<[TemporalValueAddress]>,
    root: TemporalValueAddress,
    remaining_uses: Arc<HashMap<TemporalValueAddress, usize>>,
    temporal_samples: Arc<HashMap<TemporalValueAddress, TemporalReads>>,
    source_times: Arc<[TimelineTime]>,
    fingerprint: [u8; 32],
    temporal_nodes: usize,
}

impl PreparedTemporalValueProgram {
    pub(super) fn contexts(&self) -> &[TemporalGraphContext] {
        &self.contexts
    }

    pub(super) fn ordered_values(&self) -> &[TemporalValueAddress] {
        &self.ordered_values
    }

    pub(super) const fn root(&self) -> TemporalValueAddress {
        self.root
    }

    pub(super) fn use_counts(&self) -> &HashMap<TemporalValueAddress, usize> {
        &self.remaining_uses
    }

    pub(super) fn temporal_sample(
        &self,
        address: TemporalValueAddress,
    ) -> Option<TemporalValueAddress> {
        match self.temporal_reads(address)? {
            TemporalReads::Blend(sample) => Some(sample),
            TemporalReads::Motion(_)
            | TemporalReads::Neighbors(_)
            | TemporalReads::Resample { .. }
            | TemporalReads::Reference(_)
            | TemporalReads::FrameOffsetSample(_)
            | TemporalReads::Window { .. } => None,
        }
    }

    pub(super) fn temporal_reads(&self, address: TemporalValueAddress) -> Option<TemporalReads> {
        self.temporal_samples.get(&address).cloned()
    }

    pub(super) fn source_times(&self) -> &[TimelineTime] {
        &self.source_times
    }

    pub(super) const fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }

    pub(super) const fn temporal_nodes(&self) -> usize {
        self.temporal_nodes
    }

    pub(super) fn context(
        &self,
        index: usize,
    ) -> Result<&TemporalGraphContext, EffectTemporalExecutionError> {
        self.contexts
            .get(index)
            .ok_or(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "time-expanded graph context is missing",
            })
    }

    pub(super) fn address_for_input(
        &self,
        context: usize,
        node_id: EffectGraphNodeId,
    ) -> Result<TemporalValueAddress, EffectTemporalExecutionError> {
        let graph = &self.context(context)?.graph;
        let node = graph.graph().node(node_id).ok_or(
            EffectTemporalExecutionError::UnsupportedGraphNode { node_id, kind: "missing" },
        )?;
        Ok(match node.kind {
            EffectGraphNodeKind::Source => {
                TemporalValueAddress::Source(self.context(context)?.time)
            }
            EffectGraphNodeKind::ExternalInput { slot, .. } => {
                TemporalValueAddress::Auxiliary { context, slot }
            }
            _ => TemporalValueAddress::Graph { context, node_id },
        })
    }
}

pub(super) fn prepare_temporal_value_program(
    root_graph: Arc<CompiledEffectGraph>,
    output_time: TimelineTime,
    output_frame_seed: i64,
    evaluate_sample: Option<TemporalSampleEvaluator<'_>>,
) -> Result<PreparedTemporalValueProgram, EffectTemporalExecutionError> {
    let root_output = root_graph
        .graph()
        .output
        .ok_or(EffectTemporalExecutionError::MissingGraphOutput)?;
    let mut builder = TemporalProgramBuilder {
        root_contracts: root_graph
            .stage_bindings()
            .iter()
            .map(|binding| (binding.stage_index(), binding.contract()))
            .collect(),
        contexts: vec![TemporalGraphContext {
            time: output_time,
            frame_seed: output_frame_seed,
            graph: root_graph,
        }],
        context_by_time: HashMap::from([(output_time, 0)]),
        evaluate_sample,
        visit: HashMap::new(),
        ordered_values: Vec::new(),
        remaining_uses: HashMap::new(),
        temporal_samples: HashMap::new(),
        source_times: Vec::new(),
        seen_source_times: HashSet::new(),
        temporal_nodes: 0,
    };
    let root = builder.visit_graph_value(0, root_output)?;
    let fingerprint = fingerprint_program(
        &builder.contexts,
        &builder.ordered_values,
        &builder.remaining_uses,
        &builder.temporal_samples,
        root,
    );
    Ok(PreparedTemporalValueProgram {
        contexts: builder.contexts.into(),
        ordered_values: builder.ordered_values.into(),
        root,
        remaining_uses: Arc::new(builder.remaining_uses),
        temporal_samples: Arc::new(builder.temporal_samples),
        source_times: builder.source_times.into(),
        fingerprint,
        temporal_nodes: builder.temporal_nodes,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Complete,
}

struct TemporalProgramBuilder<'a> {
    root_contracts: Vec<(usize, crate::EffectExecutionContract)>,
    contexts: Vec<TemporalGraphContext>,
    context_by_time: HashMap<TimelineTime, usize>,
    evaluate_sample: Option<TemporalSampleEvaluator<'a>>,
    visit: HashMap<TemporalValueAddress, VisitState>,
    ordered_values: Vec<TemporalValueAddress>,
    remaining_uses: HashMap<TemporalValueAddress, usize>,
    temporal_samples: HashMap<TemporalValueAddress, TemporalReads>,
    source_times: Vec<TimelineTime>,
    seen_source_times: HashSet<TimelineTime>,
    temporal_nodes: usize,
}

impl TemporalProgramBuilder<'_> {
    fn visit_graph_value(
        &mut self,
        context: usize,
        node_id: EffectGraphNodeId,
    ) -> Result<TemporalValueAddress, EffectTemporalExecutionError> {
        let context_ref = self.contexts.get(context).ok_or(
            EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "time-expanded graph context disappeared during preparation",
            },
        )?;
        let node = context_ref.graph.graph().node(node_id).cloned().ok_or(
            EffectTemporalExecutionError::UnsupportedGraphNode { node_id, kind: "missing" },
        )?;
        if matches!(node.kind, EffectGraphNodeKind::Source) {
            return self.visit_source(context_ref.time);
        }
        if matches!(node.kind, EffectGraphNodeKind::ExternalInput { .. }) {
            return Err(EffectTemporalExecutionError::UnsupportedGraphNode {
                node_id,
                kind: "external input used as a primary temporal value",
            });
        }
        let address = TemporalValueAddress::Graph { context, node_id };
        match self.visit.get(&address) {
            Some(VisitState::Complete) => return Ok(address),
            Some(VisitState::Visiting) => {
                return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                    reason: "time-expanded Effect dependency contains a cycle",
                });
            }
            None => {}
        }
        if self.visit.len() >= MAX_TEMPORAL_EXPANDED_VALUES {
            return Err(EffectTemporalExecutionError::TemporalProgramLimitExceeded {
                kind: "expanded values",
                limit: MAX_TEMPORAL_EXPANDED_VALUES,
            });
        }
        self.visit.insert(address, VisitState::Visiting);
        match node.kind {
            EffectGraphNodeKind::Source => unreachable!("source was normalized above"),
            EffectGraphNodeKind::ExternalInput { .. } => {
                unreachable!("external input was normalized above")
            }
            // A compiler-proven image producer is a value at this exact
            // context. Named images use the invocation service; neither role
            // introduces an eager raw-source edge here.
            EffectGraphNodeKind::CustomSource { .. } => {}
            EffectGraphNodeKind::AuxiliaryEffect { input, auxiliary, ref op, .. } => {
                let input_address = self.visit_graph_value(context, input)?;
                let auxiliary_address =
                    self.contexts[context].graph.graph().node(auxiliary).and_then(
                        |node| match node.kind {
                            EffectGraphNodeKind::ExternalInput { slot, .. } => Some(slot),
                            _ => None,
                        },
                    );
                if auxiliary_address.is_none()
                    || !matches!(
                        op,
                        crate::EffectRenderOp::CleanPlate { .. }
                            | crate::EffectRenderOp::SetMatte { .. }
                            | crate::EffectRenderOp::ChannelCombiner { .. }
                            | crate::EffectRenderOp::Fill { .. }
                            | crate::EffectRenderOp::VectorBlur { .. }
                            | crate::EffectRenderOp::CameraLensBlur { .. }
                            | crate::EffectRenderOp::MultiIdMatte { .. }
                            | crate::EffectRenderOp::DataMatte { .. }
                            | crate::EffectRenderOp::ChannelExtract { .. }
                            | crate::EffectRenderOp::AmbientOcclusion { .. }
                            | crate::EffectRenderOp::FieldDepth { .. }
                            | crate::EffectRenderOp::DepthBlur { .. }
                            | crate::EffectRenderOp::EnvironmentMap { .. }
                            | crate::EffectRenderOp::SurfaceMap { .. }
                            | crate::EffectRenderOp::LightingEffects { .. }
                    )
                {
                    return Err(EffectTemporalExecutionError::UnsupportedGraphNode {
                        node_id,
                        kind: "temporal auxiliary operation",
                    });
                }
                let auxiliary_address = self
                    .visit_auxiliary(context, auxiliary_address.expect("checked external slot"))?;
                self.add_use(input_address)?;
                self.add_use(auxiliary_address)?;
            }
            EffectGraphNodeKind::MultiSource {
                input,
                effect: crate::MultiSourceEffect::GuidedMotion(grade),
                ..
            } => {
                let stage = self.temporal_owner_stage(context, node_id, input)?;
                let shifts = grade.window().shifts();
                let mut neighbors = Vec::with_capacity(
                    crate::motion_window::MotionFilter::Interpolate(&grade).input_count(),
                );
                let mut lanes = [Vec::new(), Vec::new()];
                for &shift in shifts {
                    neighbors.push(self.visit_sample(context, stage, input, shift)?);
                    // Resolve the same author stage again at the source time.
                    // Upstream identity folds may change both node IDs and slot numbers.
                    let time = temporal_sample_time(self.contexts[context].time, shift)?;
                    let tap = self.context_for_sample(time)?;
                    let graph = &self.contexts[tap].graph;
                    let invalid = || EffectTemporalExecutionError::SampledStageContractChanged {
                        stage_index: stage,
                    };
                    let binding = graph
                        .stage_bindings()
                        .get(stage)
                        .filter(|b| b.stage_index() == stage)
                        .ok_or_else(invalid)?;
                    let ports = binding
                        .emitted_nodes()
                        .iter()
                        .find_map(|id| match &graph.graph().node(*id)?.kind {
                            EffectGraphNodeKind::MultiSource {
                                effect: crate::MultiSourceEffect::GuidedMotion(g),
                                sources,
                                ..
                            } if g.layers == grade.layers => Some(sources),
                            _ => None,
                        })
                        .ok_or_else(invalid)?;
                    for (lane, source) in lanes.iter_mut().zip(ports.iter()) {
                        if let Some(id) = source {
                            let EffectGraphNodeKind::ExternalInput { slot, .. } =
                                graph.graph().node(*id).ok_or_else(invalid)?.kind
                            else {
                                return Err(invalid());
                            };
                            lane.push((tap, slot));
                        }
                    }
                }
                for (tap, slot) in lanes.into_iter().flatten() {
                    neighbors.push(self.visit_auxiliary(tap, slot)?);
                }
                self.register_reads(address, TemporalReads::Motion(neighbors.into()))?;
            }
            EffectGraphNodeKind::MultiSource { input, sources, effect } => {
                // Historical values execute before compositor placement. Check the
                // exact tap before admitting any source leases on either backend.
                if let crate::MultiSourceEffect::Caustics(grade) = effect {
                    grade.validate_lighting()?;
                }
                let input = self.visit_graph_value(context, input)?;
                self.add_use(input)?;
                let mut slots = HashSet::new();
                for &source in sources.iter().flatten() {
                    let Some(EffectGraphNodeKind::ExternalInput { slot, .. }) =
                        self.contexts[context].graph.graph().node(source).map(|node| &node.kind)
                    else {
                        return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                            reason: "multi-source input lacks a host source binding",
                        });
                    };
                    if slots.insert(*slot) {
                        let source = self.visit_auxiliary(context, *slot)?;
                        self.add_use(source)?;
                    }
                }
            }
            EffectGraphNodeKind::UnaryEffect { input, op }
            | EffectGraphNodeKind::DomainEffect { input, op, .. } => {
                if !op.samples_entire_input() {
                    let input_address = self.visit_graph_value(context, input)?;
                    self.add_use(input_address)?;
                }
                let reads = match op {
                    crate::EffectRenderOp::FilmGrain { grade } if grade.calibration().is_some() => {
                        return Err(EffectTemporalExecutionError::InvalidTemporalOperation {
                            reason: "film grain requires a bound source calibration",
                        });
                    }
                    crate::EffectRenderOp::SpatialGrain { grade }
                        if grade.calibration().is_some() =>
                    {
                        return Err(EffectTemporalExecutionError::InvalidTemporalOperation {
                            reason: "spatial grain requires a bound source calibration",
                        });
                    }
                    crate::EffectRenderOp::TemporalFrameBlend { sample_offset, mix } => {
                        validate_temporal_blend(sample_offset, mix)?;
                        let stage = self.temporal_owner_stage(context, node_id, input)?;
                        Some(TemporalReads::Blend(self.visit_sample(
                            context,
                            stage,
                            input,
                            sample_offset,
                        )?))
                    }
                    crate::EffectRenderOp::TemporalFrameResample { first, following, weight } => {
                        validate_temporal_blend(first, weight)?;
                        let stage = self.temporal_owner_stage(context, node_id, input)?;
                        let first = self.visit_sample(context, stage, input, first)?;
                        let following = following
                            .map(|offset| self.visit_sample(context, stage, input, offset))
                            .transpose()?;
                        Some(TemporalReads::Resample { first, following })
                    }
                    crate::EffectRenderOp::TemporalGrain { grade } => {
                        if grade.calibration().is_some() {
                            return Err(EffectTemporalExecutionError::InvalidTemporalOperation {
                                reason: "temporal grain requires a bound source calibration",
                            });
                        }
                        let stage = self.temporal_owner_stage(context, node_id, input)?;
                        let mut neighbors = [None; 2];
                        for (sample, offset) in neighbors.iter_mut().zip(grade.offsets()) {
                            if let Some(offset) = offset {
                                *sample = Some(self.visit_sample(context, stage, input, offset)?);
                            }
                        }
                        Some(TemporalReads::Neighbors(neighbors))
                    }
                    _ if let Some(grade) = op.motion_filter() => {
                        let stage = self.temporal_owner_stage(context, node_id, input)?;
                        let mut neighbors = Vec::with_capacity(grade.window().shifts().len());
                        for &shift in grade.window().shifts() {
                            neighbors.push(self.visit_sample(context, stage, input, shift)?);
                        }
                        Some(TemporalReads::Motion(neighbors.into()))
                    }
                    crate::EffectRenderOp::Deflicker { grade } => {
                        let stage = self.temporal_owner_stage(context, node_id, input)?;
                        let reference = if grade.reference_offset().is_zero() {
                            None
                        } else {
                            Some(self.visit_sample(
                                context,
                                stage,
                                input,
                                grade.reference_offset(),
                            )?)
                        };
                        Some(TemporalReads::Reference(reference))
                    }
                    crate::EffectRenderOp::SimpleWireRemoval { grade, frame_shift: None }
                        if grade.style().is_spatial() =>
                    {
                        None
                    }
                    crate::EffectRenderOp::SimpleWireRemoval { grade, frame_shift } => {
                        let Some(shift) = frame_shift else {
                            return Err(EffectTemporalExecutionError::InvalidTemporalOperation {
                                reason: "simple wire removal temporal node has no frame shift",
                            });
                        };
                        if !grade.style().uses_frame_offset() {
                            return Err(EffectTemporalExecutionError::InvalidTemporalOperation {
                                reason: "simple wire removal spatial style has no temporal read",
                            });
                        }
                        let stage = self.temporal_owner_stage(context, node_id, input)?;
                        Some(TemporalReads::FrameOffsetSample(
                            self.visit_sample(context, stage, input, shift)?,
                        ))
                    }
                    crate::EffectRenderOp::AutoCorrectTemporal { grade: _, plan } => {
                        let stage = self.temporal_owner_stage(context, node_id, input)?;
                        plan.validate().map_err(|_| {
                            EffectTemporalExecutionError::InvalidTemporalOperation {
                                reason: "auto correct temporal plan is invalid",
                            }
                        })?;
                        let mut samples = [None; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES];
                        for (slot, shift) in samples.iter_mut().zip(plan.shifts()) {
                            // The zero shift is the ordinary input edge, already
                            // visited and counted once above. Neighbour slots are
                            // exact past/future samples of that entering value.
                            if !shift.is_zero() {
                                *slot = Some(self.visit_sample(context, stage, input, *shift)?);
                            }
                        }
                        Some(TemporalReads::Window { samples, len: plan.len() })
                    }
                    crate::EffectRenderOp::ShadowHighlightTemporal { grade: _, plan } => {
                        let stage = self.temporal_owner_stage(context, node_id, input)?;
                        plan.validate().map_err(|_| {
                            EffectTemporalExecutionError::InvalidTemporalOperation {
                                reason: "shadow/highlight temporal plan is invalid",
                            }
                        })?;
                        let mut samples = [None; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES];
                        for (slot, shift) in samples.iter_mut().zip(plan.shifts()) {
                            // The zero shift is the ordinary input edge, already
                            // visited and counted once above. Neighbour slots are
                            // exact past/future samples of that entering value.
                            if !shift.is_zero() {
                                *slot = Some(self.visit_sample(context, stage, input, *shift)?);
                            }
                        }
                        Some(TemporalReads::Window { samples, len: plan.len() })
                    }
                    _ => None,
                };
                if let Some(reads) = reads {
                    self.register_reads(address, reads)?;
                }
            }
            EffectGraphNodeKind::Blend { base, overlay, .. } => {
                let base = self.visit_graph_value(context, base)?;
                let overlay = self.visit_graph_value(context, overlay)?;
                self.add_use(base)?;
                self.add_use(overlay)?;
            }
            EffectGraphNodeKind::Mask { input, mask, .. } => {
                let input = self.visit_graph_value(context, input)?;
                let mask = self.visit_graph_value(context, mask)?;
                self.add_use(input)?;
                self.add_use(mask)?;
            }
            EffectGraphNodeKind::MaskSource { .. } => {}
            EffectGraphNodeKind::MaskCombine { left, right, .. } => {
                let left = self.visit_graph_value(context, left)?;
                let right = self.visit_graph_value(context, right)?;
                self.add_use(left)?;
                self.add_use(right)?;
            }
            EffectGraphNodeKind::MatteMix { base, graded, matte, .. } => {
                for input in [base, graded, matte] {
                    let input = self.visit_graph_value(context, input)?;
                    self.add_use(input)?;
                }
            }
            EffectGraphNodeKind::PreviewWindow { original, processed, .. } => {
                for input in [original, processed] {
                    let input = self.visit_graph_value(context, input)?;
                    self.add_use(input)?;
                }
            }
            EffectGraphNodeKind::GrainSampleBoxes { input, .. } => {
                let input =
                    match self.contexts[context].graph.graph().node(input).map(|node| &node.kind) {
                        Some(EffectGraphNodeKind::ExternalInput { slot, .. }) => {
                            self.visit_auxiliary(context, *slot)?
                        }
                        _ => self.visit_graph_value(context, input)?,
                    };
                self.add_use(input)?;
            }
            EffectGraphNodeKind::MultiInput { inputs, .. } => {
                if inputs.is_empty() {
                    return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                        reason: "multi-input node has no inputs",
                    });
                }
                for input in inputs {
                    let input = self.visit_graph_value(context, input)?;
                    self.add_use(input)?;
                }
            }
        }
        self.visit.insert(address, VisitState::Complete);
        self.ordered_values.push(address);
        Ok(address)
    }

    fn register_reads(
        &mut self,
        address: TemporalValueAddress,
        reads: TemporalReads,
    ) -> Result<(), EffectTemporalExecutionError> {
        self.temporal_nodes = self.temporal_nodes.checked_add(1).ok_or(
            EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "temporal node count overflowed",
            },
        )?;
        for sample in reads.values() {
            self.add_use(sample)?;
        }
        if self.temporal_samples.insert(address, reads).is_some() {
            return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "temporal graph value received duplicate sample bindings",
            });
        }

        Ok(())
    }

    fn visit_source(
        &mut self,
        time: TimelineTime,
    ) -> Result<TemporalValueAddress, EffectTemporalExecutionError> {
        let address = TemporalValueAddress::Source(time);
        if self.visit.contains_key(&address) {
            return Ok(address);
        }
        if self.visit.len() >= MAX_TEMPORAL_EXPANDED_VALUES {
            return Err(EffectTemporalExecutionError::TemporalProgramLimitExceeded {
                kind: "expanded values",
                limit: MAX_TEMPORAL_EXPANDED_VALUES,
            });
        }
        self.visit.insert(address, VisitState::Complete);
        self.ordered_values.push(address);
        if self.seen_source_times.insert(time) {
            self.source_times.push(time);
        }
        Ok(address)
    }

    /// Admit one host auxiliary raster for the exact evaluation context.
    ///
    /// The value is addressed by `(context, slot)`, so two Echo taps that reuse
    /// one compiled slot number in different contexts stay distinct values and
    /// each is materialized from its own author time.
    fn visit_auxiliary(
        &mut self,
        context: usize,
        slot: u32,
    ) -> Result<TemporalValueAddress, EffectTemporalExecutionError> {
        let address = TemporalValueAddress::Auxiliary { context, slot };
        if self.visit.contains_key(&address) {
            return Ok(address);
        }
        if self.visit.len() >= MAX_TEMPORAL_EXPANDED_VALUES {
            return Err(EffectTemporalExecutionError::TemporalProgramLimitExceeded {
                kind: "expanded values",
                limit: MAX_TEMPORAL_EXPANDED_VALUES,
            });
        }
        self.visit.insert(address, VisitState::Complete);
        self.ordered_values.push(address);
        Ok(address)
    }

    fn add_use(
        &mut self,
        address: TemporalValueAddress,
    ) -> Result<(), EffectTemporalExecutionError> {
        let uses = self.remaining_uses.entry(address).or_insert(0);
        *uses = uses.checked_add(1).ok_or(EffectTemporalExecutionError::InvalidGraphLiveness {
            reason: "time-expanded value use count overflowed",
        })?;
        Ok(())
    }

    fn temporal_owner_stage(
        &self,
        context: usize,
        node_id: EffectGraphNodeId,
        input: EffectGraphNodeId,
    ) -> Result<usize, EffectTemporalExecutionError> {
        let graph = &self.contexts[context].graph;
        let mut owners = graph
            .stage_bindings()
            .iter()
            .filter(|binding| binding.emitted_nodes().contains(&node_id));
        let owner =
            owners.next().ok_or(EffectTemporalExecutionError::UnsupportedTemporalShape {
                reason: "temporal node has no Definition-stage ownership evidence",
            })?;
        if owners.next().is_some() {
            return Err(EffectTemporalExecutionError::UnsupportedTemporalShape {
                reason: "temporal node has ambiguous Definition-stage ownership evidence",
            });
        }
        if owner.input_value() != input {
            return Err(EffectTemporalExecutionError::UnsupportedTemporalShape {
                reason: "temporal operation reads a same-stage derived value",
            });
        }
        Ok(owner.stage_index())
    }

    fn visit_sample(
        &mut self,
        context: usize,
        stage_index: usize,
        input: EffectGraphNodeId,
        offset: TimelineTime,
    ) -> Result<TemporalValueAddress, EffectTemporalExecutionError> {
        let time = self.contexts[context].time;
        let sample_time = temporal_sample_time(time, offset)?;
        if sample_time == time {
            return self.visit_graph_value(context, input);
        }
        if stage_index == 0 {
            return self.visit_source(sample_time);
        }
        let sample_context = self.context_for_sample(sample_time)?;
        let binding = self.contexts[sample_context]
            .graph
            .stage_bindings()
            .get(stage_index)
            .filter(|binding| binding.stage_index() == stage_index)
            .ok_or(EffectTemporalExecutionError::SampledStageContractChanged { stage_index })?;
        self.visit_graph_value(sample_context, binding.input_value())
    }

    fn context_for_sample(
        &mut self,
        time: TimelineTime,
    ) -> Result<usize, EffectTemporalExecutionError> {
        if let Some(context) = self.context_by_time.get(&time).copied() {
            return Ok(context);
        }
        if self.contexts.len() >= MAX_TEMPORAL_GRAPH_CONTEXTS {
            return Err(EffectTemporalExecutionError::TemporalProgramLimitExceeded {
                kind: "graph contexts",
                limit: MAX_TEMPORAL_GRAPH_CONTEXTS,
            });
        }
        let evaluator = self.evaluate_sample.as_deref_mut().ok_or(
            EffectTemporalExecutionError::UnsupportedTemporalShape {
                reason: "temporal input has upstream Effects but no exact-time graph evaluator",
            },
        )?;
        let (graph, frame_seed) = evaluator(time).map_err(|reason| {
            EffectTemporalExecutionError::SampleGraphEvaluation { time, reason }
        })?;
        admit_temporal_scalar(&graph, time)?;
        if graph.domain_plan().requires_conversion() || !graph.domain_plan().blockers.is_empty() {
            return Err(EffectTemporalExecutionError::ColorDomainUnsupported);
        }
        let sampled_contracts = graph
            .stage_bindings()
            .iter()
            .map(|binding| (binding.stage_index(), binding.contract()))
            .collect::<Vec<_>>();
        if sampled_contracts != self.root_contracts {
            let first = sampled_contracts
                .iter()
                .zip(&self.root_contracts)
                .position(|(left, right)| left != right)
                .unwrap_or(sampled_contracts.len().min(self.root_contracts.len()));
            return Err(EffectTemporalExecutionError::SampledStageContractChanged {
                stage_index: first,
            });
        }
        let index = self.contexts.len();
        self.contexts.push(TemporalGraphContext { time, frame_seed, graph });
        self.context_by_time.insert(time, index);
        Ok(index)
    }
}

fn fingerprint_program(
    contexts: &[TemporalGraphContext],
    schedule: &[TemporalValueAddress],
    remaining_uses: &HashMap<TemporalValueAddress, usize>,
    temporal_samples: &HashMap<TemporalValueAddress, TemporalReads>,
    root: TemporalValueAddress,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.effect-temporal-value-program.v2");
    hasher.update((contexts.len() as u64).to_le_bytes());
    for context in contexts {
        hash_time(&mut hasher, context.time);
        hasher.update(context.frame_seed.to_le_bytes());
        hasher.update(context.graph.semantic_fingerprint());
    }
    hasher.update((schedule.len() as u64).to_le_bytes());
    for address in schedule {
        hash_address(&mut hasher, *address);
        hasher.update(
            u64::try_from(remaining_uses.get(address).copied().unwrap_or(0))
                .unwrap_or(u64::MAX)
                .to_le_bytes(),
        );
        match temporal_samples.get(address) {
            None => hasher.update([0]),
            Some(TemporalReads::Blend(sample)) => {
                hasher.update([1]);
                hash_address(&mut hasher, *sample);
            }
            Some(TemporalReads::Neighbors(neighbors)) => {
                hasher.update([2]);
                for sample in neighbors {
                    hasher.update([u8::from(sample.is_some())]);
                    if let Some(sample) = sample {
                        hash_address(&mut hasher, *sample);
                    }
                }
            }
            Some(TemporalReads::Resample { first, following }) => {
                hasher.update([3, u8::from(following.is_some())]);
                hash_address(&mut hasher, *first);
                if let Some(following) = following {
                    hash_address(&mut hasher, *following);
                }
            }
            Some(TemporalReads::Reference(reference)) => {
                hasher.update([4, u8::from(reference.is_some())]);
                if let Some(reference) = reference {
                    hash_address(&mut hasher, *reference);
                }
            }
            Some(TemporalReads::FrameOffsetSample(sample)) => {
                hasher.update([5]);
                hash_address(&mut hasher, *sample);
            }
            Some(TemporalReads::Motion(neighbors)) => {
                hasher.update([7, neighbors.len() as u8]);
                for &neighbor in neighbors.iter() {
                    hash_address(&mut hasher, neighbor);
                }
            }
            Some(TemporalReads::Window { samples, len }) => {
                hasher.update([6, *len]);
                for sample in *samples {
                    hasher.update([u8::from(sample.is_some())]);
                    if let Some(sample) = sample {
                        hash_address(&mut hasher, sample);
                    }
                }
            }
        }
    }
    hash_address(&mut hasher, root);
    hasher.finalize().into()
}

fn hash_address(hasher: &mut Sha256, address: TemporalValueAddress) {
    match address {
        TemporalValueAddress::Source(time) => {
            hasher.update([0]);
            hash_time(hasher, time);
        }
        TemporalValueAddress::Auxiliary { context, slot } => {
            hasher.update([2]);
            hasher.update((context as u64).to_le_bytes());
            hasher.update(slot.to_le_bytes());
        }
        TemporalValueAddress::Graph { context, node_id } => {
            hasher.update([1]);
            hasher.update((context as u64).to_le_bytes());
            hasher.update(node_id.0.to_le_bytes());
        }
    }
}

//! Pre-materialization Effect-route preparation for Preview Timeline frames.
//!
//! Dynamic graph evaluation and finite-temporal extraction happen before this
//! Module. It then prepares the exact Effect route of every remaining
//! placement without decoding media or touching pixels. The root Sequence may
//! use either the complete CPU compositor or a complete Viewer Effect route.
//! Other Viewer compositing constraints remain owned by Viewer lowering. A
//! nested child still has to materialize through its complete CPU route, but
//! that resulting CPU working frame is a valid input to the parent Nested
//! Clip's own heterogeneous Effect route.

use std::sync::Arc;

use mondrian_core::timeline_data::TimelineClipExecutionRef;
use mondrian_effects::{CompiledEffectGraph, EffectFrameExtent, EffectGraphExecutionBudget};

use crate::{
    admit_timeline_render_plan_for_cpu_compositor, GpuRoute, PreparedHeterogeneousEffectRoute,
    TimelineCompositeScratch, TimelineRenderPlan, TimelineRenderPlanElement,
    TimelineTransitionInputPlan,
};

/// Exact route selected for one evaluated placement's current-frame Effect
/// graph.
#[derive(Debug, Clone)]
pub enum PreparedTimelinePreviewEffectRoute {
    /// The complete graph lowers to the Viewer GPU implementation.
    Gpu,
    /// The complete graph has one prepared CPU-F32 prefix and GPU-F32 suffix.
    Heterogeneous(PreparedHeterogeneousEffectRoute),
    /// The graph requires the complete CPU compositor path.
    Cpu {
        processor_input: Option<Arc<crate::PreparedTimelineClipInputPlan>>,
    },
}

impl PreparedTimelinePreviewEffectRoute {
    /// Bind the actual original title crop after production, before executing
    /// its prepared CPU prefix. Route selection and dispatch stay unchanged.
    pub fn bind_title_raster(
        &mut self,
        raster: &crate::BasicTitleRasterFrame,
        producer_resolution: mondrian_core::Resolution,
    ) -> Result<(), crate::TimelineTemporalPreparationError> {
        let Some(plan) = self.processor_input_plan() else {
            return Ok(());
        };
        let plan = Arc::new(plan.as_ref().clone().with_title_raster(raster, producer_resolution)?);
        match self {
            Self::Cpu { processor_input } => *processor_input = Some(plan),
            Self::Heterogeneous(route) => route.bind_clip_input(plan),
            Self::Gpu => {}
        }
        Ok(())
    }

    pub fn processor_input_plan(&self) -> Option<&Arc<crate::PreparedTimelineClipInputPlan>> {
        match self {
            Self::Gpu => None,
            Self::Cpu { processor_input } => processor_input.as_ref(),
            Self::Heterogeneous(route) => route.clip_input_plan(),
        }
    }

    /// Whether source materialization must provide a CPU working-linear frame.
    pub const fn requires_cpu_working_frame(&self) -> bool {
        !matches!(self, Self::Gpu)
    }

    /// Prepared heterogeneous route, when that exact path was selected.
    pub const fn heterogeneous(&self) -> Option<&PreparedHeterogeneousEffectRoute> {
        match self {
            Self::Heterogeneous(route) => Some(route),
            Self::Gpu | Self::Cpu { .. } => None,
        }
    }
}

#[derive(Debug, Clone)]
struct PreparedTimelinePreviewEffectRouteEntry {
    placement: TimelineClipExecutionRef,
    graph_fingerprint: [u8; 32],
    requires_input_service: bool,
    route: PreparedTimelinePreviewEffectRoute,
}

/// Physical source shape available before one placement's Effect graph runs.
///
/// This is deliberately more precise than a generic "heterogeneous supported"
/// flag: a prepared CPU prefix needs an independently materialized CPU working
/// frame. A procedural Solid can be generated under that same execution
/// authority, while an Adjustment would require reading back the
/// already-composited GPU accumulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimelinePreviewEffectSource {
    MediaCpuWorkingFrame,
    NodeRasterCpuWorkingFrame,
    NestedCpuWorkingFrame,
    CompositedAccumulator,
}

impl TimelinePreviewEffectSource {
    fn cpu_prefix_extent(
        self,
        placement: TimelineClipExecutionRef,
        node_extent: EffectFrameExtent,
        nested_extent: &mut impl FnMut(TimelineClipExecutionRef) -> Option<EffectFrameExtent>,
    ) -> Result<Option<EffectFrameExtent>, TimelinePreviewEffectRouteError> {
        match self {
            Self::MediaCpuWorkingFrame | Self::NodeRasterCpuWorkingFrame => Ok(Some(node_extent)),
            Self::NestedCpuWorkingFrame => nested_extent(placement).map(Some).ok_or(
                TimelinePreviewEffectRouteError::MissingNestedMaterializationExtent { placement },
            ),
            Self::CompositedAccumulator => Ok(None),
        }
    }
}

/// Immutable per-Sequence route ledger prepared before source
/// materialization.
#[derive(Debug, Clone, Default)]
pub struct PreparedTimelinePreviewEffectRoutes {
    entries: Arc<[PreparedTimelinePreviewEffectRouteEntry]>,
    cpu_compositor_blocker: Option<Arc<str>>,
    interactive_approximation: bool,
}

impl PreparedTimelinePreviewEffectRoutes {
    /// Route every placement through the complete CPU compositor for ordered
    /// work. Keep graph admission and the route selection tied to the same node.
    pub fn prepare_ordered<T>(
        node: &crate::PreparedVisualFrameNode<T>,
        scratch: &TimelineCompositeScratch,
        preflight: Option<&mut mondrian_effects::EffectSequentialRenderPreflight>,
    ) -> Result<Self, TimelinePreviewEffectRouteError> {
        node.admit_cpu_compositing(scratch, preflight).map_err(|error| {
            TimelinePreviewEffectRouteError::OrderedCpu(error.to_string().into())
        })?;
        let mut entries = Vec::new();
        visit_plan_graphs(node.evaluation().plan(), &mut |placement, graph, _| {
            entries.push(PreparedTimelinePreviewEffectRouteEntry {
                placement,
                graph_fingerprint: graph.semantic_fingerprint(),
                requires_input_service: graph.requires_processor_input_service(),
                route: PreparedTimelinePreviewEffectRoute::Cpu { processor_input: None },
            });
            Ok(())
        })?;
        Self {
            entries: entries.into(),
            cpu_compositor_blocker: None,
            interactive_approximation: false,
        }
        .bind_clip_processor_inputs(node.program(), node.evaluation().execution_request())
    }

    /// Carry original Clip input semantics through the route's actual CPU job.
    /// Scheduling authority is supplied only when that job starts.
    pub fn bind_clip_processor_inputs(
        mut self,
        program: &Arc<crate::PreparedVisualProgram>,
        owner: &crate::TimelineFrameExecutionRequest,
    ) -> Result<Self, TimelinePreviewEffectRouteError> {
        for entry in Arc::make_mut(&mut self.entries) {
            if !entry.requires_input_service {
                continue;
            }
            let plan = Arc::new(
                program
                    .clip_processor_input_plan(entry.placement, owner)
                    .map_err(TimelinePreviewEffectRouteError::ProcessorInput)?,
            );
            match &mut entry.route {
                PreparedTimelinePreviewEffectRoute::Heterogeneous(route) => {
                    route.bind_clip_input(plan)
                }
                PreparedTimelinePreviewEffectRoute::Cpu { processor_input } => {
                    *processor_input = Some(plan)
                }
                PreparedTimelinePreviewEffectRoute::Gpu => {}
            }
        }
        Ok(self)
    }
    /// Prepare every current-frame graph route under exact source rasters and
    /// one heterogeneous graph-planning grant.
    ///
    /// `nested_extent` must resolve the canonical current child binding from
    /// the already-prepared visual closure. It is queried only when a Nested
    /// placement cannot use the complete GPU route and needs a CPU prefix.
    pub fn prepare(
        plan: &TimelineRenderPlan,
        node_extent: EffectFrameExtent,
        heterogeneous_budget: EffectGraphExecutionBudget,
        scratch: &mut TimelineCompositeScratch,
        nested_extent: impl FnMut(TimelineClipExecutionRef) -> Option<EffectFrameExtent>,
    ) -> Result<Self, TimelinePreviewEffectRouteError> {
        Self::prepare_with_interaction(
            plan,
            node_extent,
            heterogeneous_budget,
            scratch,
            false,
            nested_extent,
        )
    }

    /// Prepare a current Viewer node during a user seek. If this node
    /// contains an eligible stateful stage, the complete CPU route is used.
    pub fn prepare_interactive(
        plan: &TimelineRenderPlan,
        node_extent: EffectFrameExtent,
        heterogeneous_budget: EffectGraphExecutionBudget,
        scratch: &mut TimelineCompositeScratch,
        nested_extent: impl FnMut(TimelineClipExecutionRef) -> Option<EffectFrameExtent>,
    ) -> Result<Self, TimelinePreviewEffectRouteError> {
        Self::prepare_with_interaction(
            plan,
            node_extent,
            heterogeneous_budget,
            scratch,
            true,
            nested_extent,
        )
    }

    fn prepare_with_interaction(
        plan: &TimelineRenderPlan,
        node_extent: EffectFrameExtent,
        heterogeneous_budget: EffectGraphExecutionBudget,
        scratch: &mut TimelineCompositeScratch,
        allow_interactive_approximation: bool,
        mut nested_extent: impl FnMut(TimelineClipExecutionRef) -> Option<EffectFrameExtent>,
    ) -> Result<Self, TimelinePreviewEffectRouteError> {
        let mut needs_continuity = false;
        if allow_interactive_approximation {
            visit_plan_graphs(plan, &mut |_, graph, _| {
                needs_continuity |= graph.execution_envelope().requires_continuity_session();
                Ok(())
            })?;
        }
        let cpu_admission = if needs_continuity {
            crate::timeline_composite::admit_timeline_interactive_preview(plan)
        } else {
            admit_timeline_render_plan_for_cpu_compositor(plan)
        };
        let interactive_approximation = needs_continuity && cpu_admission.is_ok();
        let cpu_compositor_blocker = cpu_admission.err().map(|error| Arc::from(error.to_string()));
        let mut entries = Vec::new();
        visit_plan_graphs(plan, &mut |placement, graph, source| {
            let route = if interactive_approximation
                || (source == TimelinePreviewEffectSource::MediaCpuWorkingFrame
                    && graph.image_scale_requirement()
                        == mondrian_effects::EffectImageScaleRequirement::Unit)
            {
                // A Full media raster is independent of the node canvas. The current
                // heterogeneous ledger is sized to that canvas, so keep the complete
                // graph on the existing source-before-composite CPU route.
                PreparedTimelinePreviewEffectRoute::Cpu { processor_input: None }
            } else if scratch.get_or_lower_effect_gpu_plan(graph).is_ok()
                || (source != TimelinePreviewEffectSource::CompositedAccumulator
                    && matches!(scratch.get_or_lower_effect_gpu_route(graph),
                        Ok(GpuRoute::Spatial(pipeline)) if pipeline.requires_image_sampling()
                            || (source == TimelinePreviewEffectSource::MediaCpuWorkingFrame
                                && admits_native_spatial_input(&pipeline, node_extent, scratch))))
            {
                PreparedTimelinePreviewEffectRoute::Gpu
            } else if let Some(extent) =
                source.cpu_prefix_extent(placement, node_extent, &mut nested_extent)?
            {
                PreparedHeterogeneousEffectRoute::prepare(
                    Arc::clone(graph),
                    extent,
                    heterogeneous_budget,
                )
                .map(PreparedTimelinePreviewEffectRoute::Heterogeneous)
                .unwrap_or(PreparedTimelinePreviewEffectRoute::Cpu { processor_input: None })
            } else {
                PreparedTimelinePreviewEffectRoute::Cpu { processor_input: None }
            };
            entries.push(PreparedTimelinePreviewEffectRouteEntry {
                placement,
                graph_fingerprint: graph.semantic_fingerprint(),
                requires_input_service: graph.requires_processor_input_service(),
                route,
            });
            Ok(())
        })?;
        Ok(Self {
            entries: entries.into(),
            cpu_compositor_blocker,
            interactive_approximation,
        })
    }

    /// This current node requires interactive CPU work and degraded presentation.
    pub const fn uses_interactive_approximation(&self) -> bool {
        self.interactive_approximation
    }

    /// Prove that the root Sequence has one complete Effect execution route.
    pub fn admit_root(&self) -> Result<(), TimelinePreviewEffectRouteError> {
        if self.cpu_compositor_blocker.is_none()
            || self
                .entries
                .iter()
                .all(|entry| !matches!(entry.route, PreparedTimelinePreviewEffectRoute::Cpu { .. }))
        {
            return Ok(());
        }
        let viewer_blocked_placements = self
            .entries
            .iter()
            .filter(|entry| matches!(entry.route, PreparedTimelinePreviewEffectRoute::Cpu { .. }))
            .count();
        let Some(cpu_blocker) = &self.cpu_compositor_blocker else {
            return Ok(());
        };
        Err(TimelinePreviewEffectRouteError::NoCompleteRootRoute {
            cpu_blocker: Arc::clone(cpu_blocker),
            viewer_blocked_placements,
        })
    }

    /// Prove that a nested Sequence can materialize through the current CPU
    /// working-frame Adapter.
    pub fn admit_nested_materialization(&self) -> Result<(), TimelinePreviewEffectRouteError> {
        match &self.cpu_compositor_blocker {
            None => Ok(()),
            Some(cpu_blocker) => Err(
                TimelinePreviewEffectRouteError::NestedMaterializationRequiresCpu {
                    cpu_blocker: Arc::clone(cpu_blocker),
                },
            ),
        }
    }

    /// Resolve the frozen route for one exact placement and graph identity.
    pub fn route_for(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
    ) -> Result<&PreparedTimelinePreviewEffectRoute, TimelinePreviewEffectRouteError> {
        self.entry_for(placement, graph).map(|entry| &entry.route)
    }

    pub fn processor_input_plan_for(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
    ) -> Result<Option<&Arc<crate::PreparedTimelineClipInputPlan>>, TimelinePreviewEffectRouteError>
    {
        self.entry_for(placement, graph).map(|entry| entry.route.processor_input_plan())
    }

    fn entry_for(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
    ) -> Result<&PreparedTimelinePreviewEffectRouteEntry, TimelinePreviewEffectRouteError> {
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.placement == placement)
            .ok_or(TimelinePreviewEffectRouteError::MissingPlacement { placement })?;
        let actual = graph.semantic_fingerprint();
        if entry.graph_fingerprint != actual {
            return Err(TimelinePreviewEffectRouteError::GraphIdentityChanged { placement });
        }
        Ok(entry)
    }
}

/// Fail-closed route-ledger validation error.
#[derive(Debug, Clone, thiserror::Error)]
pub enum TimelinePreviewEffectRouteError {
    /// A required complete-image graph could not be admitted at this sample.
    #[error("ordered CPU compositor admission failed: {0}")]
    OrderedCpu(Arc<str>),
    /// Clip input semantics did not belong to this frame's original program.
    #[error("Timeline processor input binding failed: {0}")]
    ProcessorInput(crate::TimelineTemporalPreparationError),
    /// Full-source temporal ROI coordinates have no producer in this slice.
    #[error("Unit-scale temporal source materialization is unsupported for {placement:?}")]
    UnitScaleTemporalUnsupported {
        /// Exact original temporal graph placement, before current-frame rewriting.
        placement: TimelineClipExecutionRef,
    },
    /// Neither the complete CPU compositor nor the complete Viewer Effect
    /// route can execute the root plan.
    #[error(
        "root Timeline has no complete Effect route: CPU compositor blocked by {cpu_blocker}; Viewer Effect route has {viewer_blocked_placements} CPU-only placement(s)"
    )]
    NoCompleteRootRoute {
        /// Canonical CPU admission diagnostic.
        cpu_blocker: Arc<str>,
        /// Placements that cannot enter GPU or heterogeneous execution.
        viewer_blocked_placements: usize,
    },
    /// Nested Sequence materialization currently produces a CPU working frame.
    #[error("nested Timeline cannot materialize through the CPU Adapter: {cpu_blocker}")]
    NestedMaterializationRequiresCpu {
        /// Canonical CPU admission diagnostic.
        cpu_blocker: Arc<str>,
    },
    /// The canonical closure did not expose the current child raster needed by
    /// a parent Nested Clip's CPU prefix.
    #[error("Timeline Effect route has no nested materialization extent for {placement:?}")]
    MissingNestedMaterializationExtent {
        /// Parent placement whose exact child binding is missing.
        placement: TimelineClipExecutionRef,
    },
    /// Materialization requested a placement absent from the prepared ledger.
    #[error("Timeline Effect route ledger has no placement {placement:?}")]
    MissingPlacement {
        /// Missing evaluated placement.
        placement: TimelineClipExecutionRef,
    },
    /// The graph no longer matches the immutable pre-materialization decision.
    #[error("Timeline Effect graph identity changed after route preparation for {placement:?}")]
    GraphIdentityChanged {
        /// Placement whose graph changed.
        placement: TimelineClipExecutionRef,
    },
}

// Freeze the media carrier before decode. A complete direct GPU chain does
// not need CPU pixels merely because its kernels have no sampling overrides.
// The Viewer still admits the exact source grid and active frame grant.
fn admits_native_spatial_input(
    pipeline: &mondrian_effects::CompiledEffectGpuPipeline,
    extent: EffectFrameExtent,
    scratch: &mut TimelineCompositeScratch,
) -> bool {
    if pipeline.processing_domain() != mondrian_effects::EffectColorDomain::SceneLinearRgb
        || pipeline.requires_scene_projection()
        // Avoid constructing private workspaces (e.g. geometry packets)
        // during carrier selection. Only single-plane draws qualify here.
        || pipeline.stages().iter().any(|stage| {
            matches!(stage, mondrian_effects::EffectGpuStage::Spatial { pass, .. }
                if !matches!(crate::spatial_pass_gpu::EffectSpatialGpu::texture_pass_count(pass), Ok(1)))
        })
    {
        return false;
    }
    let (width, height) = (extent.width(), extent.height());
    crate::gpu_spatial_chain_plan(pipeline, width, height).is_ok_and(|plan| {
        plan.alternating_output_extent().is_some()
            && crate::choose_spatial_chain(
                &plan,
                width,
                height,
                true,
                scratch.spatial_chain_preference(),
            )
            .use_gpu
    })
}

fn visit_plan_graphs(
    plan: &TimelineRenderPlan,
    visitor: &mut impl FnMut(
        TimelineClipExecutionRef,
        &Arc<CompiledEffectGraph>,
        TimelinePreviewEffectSource,
    ) -> Result<(), TimelinePreviewEffectRouteError>,
) -> Result<(), TimelinePreviewEffectRouteError> {
    for element in &plan.elements {
        match element {
            TimelineRenderPlanElement::Media(layer) => {
                visitor(
                    layer.placement,
                    &layer.effect_graph,
                    TimelinePreviewEffectSource::MediaCpuWorkingFrame,
                )?;
            }
            TimelineRenderPlanElement::BasicTitle(layer) => {
                visitor(
                    layer.placement,
                    &layer.effect_graph,
                    TimelinePreviewEffectSource::NodeRasterCpuWorkingFrame,
                )?;
            }
            TimelineRenderPlanElement::NestedSequence(layer) => {
                visitor(
                    layer.placement,
                    &layer.effect_graph,
                    TimelinePreviewEffectSource::NestedCpuWorkingFrame,
                )?;
            }
            TimelineRenderPlanElement::SolidColor(layer) => {
                visitor(
                    layer.placement,
                    &layer.effect_graph,
                    TimelinePreviewEffectSource::NodeRasterCpuWorkingFrame,
                )?;
            }
            TimelineRenderPlanElement::Adjustment(layer) => {
                visitor(
                    layer.placement,
                    &layer.effect_graph,
                    TimelinePreviewEffectSource::CompositedAccumulator,
                )?;
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                visit_transition_graph(&transition.left, visitor)?;
                visit_transition_graph(&transition.right, visitor)?;
            }
            // The named provider owns a two-input operation, not a Clip graph.
            TimelineRenderPlanElement::TimelineGrade(_)
            | TimelineRenderPlanElement::RegisteredTransition(_) => {}
        }
    }
    Ok(())
}

fn visit_transition_graph(
    input: &TimelineTransitionInputPlan,
    visitor: &mut impl FnMut(
        TimelineClipExecutionRef,
        &Arc<CompiledEffectGraph>,
        TimelinePreviewEffectSource,
    ) -> Result<(), TimelinePreviewEffectRouteError>,
) -> Result<(), TimelinePreviewEffectRouteError> {
    match input {
        TimelineTransitionInputPlan::Transparent => {}
        TimelineTransitionInputPlan::Media(layer) => {
            visitor(
                layer.placement,
                &layer.effect_graph,
                TimelinePreviewEffectSource::MediaCpuWorkingFrame,
            )?;
        }
        TimelineTransitionInputPlan::BasicTitle(layer) => {
            visitor(
                layer.placement,
                &layer.effect_graph,
                TimelinePreviewEffectSource::NodeRasterCpuWorkingFrame,
            )?;
        }
        TimelineTransitionInputPlan::NestedSequence(layer) => {
            visitor(
                layer.placement,
                &layer.effect_graph,
                TimelinePreviewEffectSource::NestedCpuWorkingFrame,
            )?;
        }
        TimelineTransitionInputPlan::SolidColor(layer) => {
            visitor(
                layer.placement,
                &layer.effect_graph,
                TimelinePreviewEffectSource::NodeRasterCpuWorkingFrame,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod source_materialization_tests {
    use super::*;
    use crate::timeline_composite::source_materialization_tests::{source_graph, source_plan};

    #[test]
    fn direct_media_chain_keeps_native_decode_unless_cpu_is_requested() {
        use mondrian_effects::{
            compile_reference_render_graph, ChromaticAberrationRemovalGrade,
            EffectGraphBuilderState, EffectRenderOp,
        };
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::ChromaticAberrationRemoval {
            grade: ChromaticAberrationRemovalGrade::new(0.75, 0., 1., [0.5, 0.5]).unwrap(),
        });
        let graph = compile_reference_render_graph(builder.finish()).unwrap();
        let mut plan = source_plan(graph.clone());
        let crate::TimelineRenderPlanElement::SolidColor(layer) = &plan.elements[0] else {
            panic!("solid source plan")
        };
        let placement = layer.placement;
        plan.elements[0] = crate::TimelineRenderPlanElement::Media(crate::TimelineMediaPlan {
            placement,
            asset_id: mondrian_core::AssetId::new(),
            analysis: None,
            color_space_override: None,
            pixel_aspect_ratio_override: None,
            field_order_override: None,
            alpha_interpretation: Default::default(),
            frame_rate_override: None,
            source_sample: mondrian_core::SourceSampleTarget::covering(
                mondrian_core::TimelineTime::ZERO,
            ),
            opacity: 1.0,
            blend_mode: mondrian_core::types::BlendMode::Normal,
            transform: [1., 0., 0., 0., 1., 0.],
            effect_graph: graph.clone(),
            frame_seed: 0,
            auto_tone_map: false,
        });
        for (preference, cpu) in [
            (crate::SpatialChainPreference::Auto, false),
            (crate::SpatialChainPreference::ForceCpu, true),
        ] {
            let mut scratch = TimelineCompositeScratch::default();
            scratch.set_spatial_chain_preference(preference);
            let routes = PreparedTimelinePreviewEffectRoutes::prepare(
                &plan,
                EffectFrameExtent::new(1920, 1080),
                EffectGraphExecutionBudget::new(0, 0, 0, 0, 0),
                &mut scratch,
                |_| None,
            )
            .unwrap();
            assert_eq!(
                routes.route_for(placement, &graph).unwrap().requires_cpu_working_frame(),
                cpu
            );
        }
    }

    #[test]
    fn preview_smear_route_does_not_require_cpu_prefix_allocation() {
        use mondrian_effects::{
            compile_reference_render_graph,
            mask_deformation::{MaskDeformation, MaskDeformationControls},
            EffectGraphBuilderState, EffectRenderOp, MaskShape,
        };

        let rect = |x, size| MaskShape::Rectangle {
            x,
            y: x,
            width: size,
            height: size,
            corner_radius: 0.0,
        };
        let grade = MaskDeformation::new(
            &rect(0.3, 0.4),
            &rect(0.05, 0.9),
            MaskDeformationControls {
                target: [0.56, 0.5],
                angle_degrees: 30.0,
                scale: 1.0,
                strength: 1.0,
                elasticity: 1,
                density: 2,
            },
        )
        .unwrap();
        let mut graph = EffectGraphBuilderState::new();
        graph.append_unary(EffectRenderOp::Smear { grade: Arc::new(grade) });
        let plan = source_plan(compile_reference_render_graph(graph.finish()).unwrap());
        let mut scratch = TimelineCompositeScratch::default();
        let routes = PreparedTimelinePreviewEffectRoutes::prepare(
            &plan,
            EffectFrameExtent::new(37, 23),
            EffectGraphExecutionBudget::new(0, 0, 0, 0, 0),
            &mut scratch,
            |_| None,
        )
        .unwrap();
        let crate::TimelineRenderPlanElement::SolidColor(layer) = &plan.elements[0] else {
            panic!("solid source plan")
        };
        let route = routes.route_for(layer.placement, &layer.effect_graph).unwrap();
        assert!(matches!(route, PreparedTimelinePreviewEffectRoute::Gpu));
        assert!(!route.requires_cpu_working_frame());
    }

    #[test]
    fn preview_root_and_nested_routes_admit_no_image_sources_without_advancing_them() {
        let (graph, probe) = source_graph();
        let plan = source_plan(graph);
        let mut scratch = TimelineCompositeScratch::default();
        let routes = PreparedTimelinePreviewEffectRoutes::prepare(
            &plan,
            EffectFrameExtent::new(3, 2),
            EffectGraphExecutionBudget::new(1 << 20, 1 << 20, 1 << 20, 32, 64),
            &mut scratch,
            |_| None,
        )
        .unwrap();
        routes.admit_root().unwrap();
        routes.admit_nested_materialization().unwrap();
        let crate::TimelineRenderPlanElement::SolidColor(layer) = &plan.elements[0] else {
            panic!("solid source plan")
        };
        assert!(matches!(
            routes.route_for(layer.placement, &layer.effect_graph).unwrap(),
            PreparedTimelinePreviewEffectRoute::Cpu { .. }
        ));
        probe.assert_untouched();
    }
}

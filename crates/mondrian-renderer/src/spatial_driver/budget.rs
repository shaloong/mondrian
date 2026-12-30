//! Account for table resources separately from pool slots. A direct
//! dispatch consumes the preceding handle, it does not copy that handle
//! into a new source texture.
use super::{
    texture_bytes, EffectFrameExtent, GpuSpatialChainBlocker, GPU_SPATIAL_SCRATCH_BUDGET_BYTES,
};
use crate::GpuVisualFrameActiveTextureDemand;

pub(super) struct ChainWorkspace {
    current: EffectFrameExtent,
    follows_direct: bool,
    direct_rasters: u64,
    /// Stage-local buffers and private textures, never table outputs.
    pub(super) private_bytes: u64,
    /// All outputs retained in the frame table, including pooled copy-outs.
    pub(super) outputs: GpuVisualFrameActiveTextureDemand,
}

fn bytes(extent: EffectFrameExtent) -> u64 {
    texture_bytes(extent.width(), extent.height())
}

impl ChainWorkspace {
    pub(super) fn new(source: EffectFrameExtent) -> Self {
        Self {
            current: source,
            follows_direct: false,
            direct_rasters: 0,
            private_bytes: 0,
            outputs: GpuVisualFrameActiveTextureDemand::default(),
        }
    }

    fn record_output(&mut self, output: EffectFrameExtent) {
        self.current = output;
        self.outputs.bytes = self.outputs.bytes.saturating_add(bytes(output));
        self.outputs.textures = self.outputs.textures.saturating_add(1);
    }

    /// A point pass or a pool copy-out writes a fresh frame-table handle.
    /// The active-frame grant retains every such handle. Only a subsequent
    /// direct kernel brings this image into the spatial working set, as its
    /// source. This includes point outputs between two direct kernels.
    pub(super) fn table_output(&mut self, output: EffectFrameExtent) {
        self.follows_direct = false;
        self.record_output(output);
    }

    fn next_raster_bytes(&self, output: EffectFrameExtent) -> u64 {
        let source = if self.follows_direct {
            0
        } else {
            bytes(self.current)
        };
        source.saturating_add(bytes(output))
    }

    /// Reserve one real destination. Empty geometry does not call this
    /// method, so the next operation still consumes the same input handle.
    pub(super) fn direct(&mut self, output: EffectFrameExtent, private: u64) {
        self.direct_rasters = self.direct_rasters.saturating_add(self.next_raster_bytes(output));
        self.private_bytes = self.private_bytes.saturating_add(private);
        self.follows_direct = true;
        self.record_output(output);
    }

    /// Dedicated kernels also guard their standalone input + output + private
    /// resources. The chain owns the two boundary images, once per handle.
    pub(super) fn dedicated(&mut self, output: EffectFrameExtent, working: u64, private: u64) {
        debug_assert_eq!(
            working,
            bytes(self.current).saturating_add(bytes(output)).saturating_add(private)
        );
        self.direct(output, private);
    }

    /// Bound allocations during planning as well as at final admission.
    pub(super) fn remaining(&self, extra: u64) -> Result<u64, GpuSpatialChainBlocker> {
        let required_bytes =
            self.direct_rasters.saturating_add(self.private_bytes).saturating_add(extra);
        GPU_SPATIAL_SCRATCH_BUDGET_BYTES.checked_sub(required_bytes).ok_or(
            GpuSpatialChainBlocker::ScratchBudgetExceeded {
                required_bytes,
                budget_bytes: GPU_SPATIAL_SCRATCH_BUDGET_BYTES,
            },
        )
    }

    /// A geometry packet has to fit alongside its yet-to-be-written raster.
    pub(super) fn packet_capacity(
        &self,
        output: EffectFrameExtent,
    ) -> Result<u64, GpuSpatialChainBlocker> {
        self.remaining(self.next_raster_bytes(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spatial_driver::{gpu_spatial_chain_plan, GpuSpatialChainPlan};
    use mondrian_effects::{
        compile_reference_render_graph, lower_effect_graph_to_gpu_pipeline,
        EffectGraphBuilderState, EffectRenderOp, InvertChannels, MotionWarpGrade,
    };

    fn warp() -> EffectRenderOp {
        let grade = MotionWarpGrade::reframe([0.1, 0.1, 0.9, 0.9], [0., 0., 1., 1.]).unwrap();
        assert_eq!(grade.gpu_payload_bytes(), 56);
        EffectRenderOp::MotionWarp { grade: std::sync::Arc::new(grade) }
    }

    fn point() -> EffectRenderOp {
        EffectRenderOp::Invert {
            channels: InvertChannels::RedGreenAlpha,
            blend_with_original: 0.25,
        }
    }

    fn plan(
        ops: impl IntoIterator<Item = EffectRenderOp>,
        width: u32,
    ) -> Result<GpuSpatialChainPlan, GpuSpatialChainBlocker> {
        let mut graph = EffectGraphBuilderState::new();
        for op in ops {
            graph.append_unary(op);
        }
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        gpu_spatial_chain_plan(&pipeline, width, 2160)
    }

    #[test]
    fn spatial_chain_direct_passes_share_handles_and_charge_intervening_points() {
        let dci = plan([warp(), warp()], 4096).unwrap();
        assert_eq!(dci.spatial_passes, 2);
        assert_eq!(dci.scratch_texture_request(), 0);
        assert_eq!(dci.scratch_bytes, 112);
        assert_eq!(
            dci.stage_outputs,
            GpuVisualFrameActiveTextureDemand { textures: 2, bytes: 2 * 4096 * 2160 * 16 }
        );
        let uhd = plan([warp(), point(), warp()], 3840).unwrap();
        assert_eq!(uhd.point_stages, 1);
        assert_eq!(uhd.stage_outputs.textures, 3);
        assert_eq!(uhd.scratch_bytes, 112);
        assert_eq!(
            plan([warp(), point(), warp()], 4096).unwrap_err(),
            GpuSpatialChainBlocker::ScratchBudgetExceeded {
                required_bytes: 4 * 4096 * 2160 * 16 + 112,
                budget_bytes: GPU_SPATIAL_SCRATCH_BUDGET_BYTES,
            }
        );
    }

    #[test]
    fn spatial_chain_direct_working_set_excludes_point_only_boundaries() {
        let plane = 4096 * 2160 * 16;
        let pass = plan([point(), warp(), point()], 4096).unwrap();
        assert_eq!(pass.point_stages, 2);
        assert_eq!(pass.spatial_passes, 1);
        assert_eq!(pass.scratch_bytes, 56);
        assert_eq!(
            pass.stage_outputs,
            GpuVisualFrameActiveTextureDemand { bytes: 3 * plane, textures: 3 }
        );
        let extent = EffectFrameExtent::new(4096, 2160);
        let mut set = ChainWorkspace::new(extent);
        set.table_output(extent);
        set.direct(extent, 56);
        set.table_output(extent);
        assert_eq!(
            set.remaining(0).unwrap(),
            GPU_SPATIAL_SCRATCH_BUDGET_BYTES - 2 * plane - 56
        );
    }

    #[test]
    fn spatial_chain_point_output_has_no_phantom_pool() {
        let plan = plan([point(), point()], 4096).unwrap();
        assert_eq!(plan.point_stages, 1);
        assert_eq!(plan.spatial_passes, 0);
        assert_eq!(plan.scratch_texture_request(), 0);
        assert_eq!(plan.scratch_bytes, 0);
        assert_eq!(
            plan.stage_outputs,
            GpuVisualFrameActiveTextureDemand { bytes: 4096 * 2160 * 16, textures: 1 }
        );
    }

    #[test]
    fn spatial_chain_multipass_scratch_is_additional_to_the_shared_boundary() {
        let blur = || EffectRenderOp::GaussianBlur { radius: 3. };
        let plane = 3840 * 2160 * 16;
        let single = plan([blur()], 3840).unwrap();
        let pair = plan([warp(), blur()], 3840).unwrap();
        assert!(single.spatial_passes > 1);
        assert_eq!(pair.spatial_passes, 1 + single.spatial_passes);
        assert_eq!(pair.scratch_texture_demand(), Some(1));
        assert_eq!(pair.scratch_bytes, single.scratch_bytes + 56);
        assert_eq!(pair.stage_outputs.bytes, 2 * plane);
        assert!(pair.scratch_bytes > plane);
        assert_eq!(
            plan([warp(), blur()], 4096).unwrap_err(),
            GpuSpatialChainBlocker::ScratchBudgetExceeded {
                required_bytes: 4 * 4096 * 2160 * 16 + pair.scratch_bytes - plane,
                budget_bytes: GPU_SPATIAL_SCRATCH_BUDGET_BYTES,
            }
        );
    }

    #[test]
    fn spatial_chain_packet_grant_distinguishes_a_copy_out_from_an_empty_stage() {
        let initial = EffectFrameExtent::new(64, 32);
        let enlarged = EffectFrameExtent::new(128, 64);
        let mut set = ChainWorkspace::new(initial);
        let cost = bytes(initial) + bytes(enlarged) + 256;
        set.dedicated(enlarged, cost, 256);
        let before = set.packet_capacity(enlarged).unwrap();
        assert_eq!(
            before,
            GPU_SPATIAL_SCRATCH_BUDGET_BYTES - cost - bytes(enlarged)
        );
        // No-op geometry must not sever the direct boundary. A pooled
        // stage, on the other hand, writes a new table texture.
        assert_eq!(set.outputs.textures, 1);
        set.table_output(enlarged);
        assert_eq!(
            set.packet_capacity(enlarged).unwrap(),
            before - bytes(enlarged)
        );
        set.direct(enlarged, 16);
        assert_eq!(set.outputs.textures, 3);
        assert_eq!(set.private_bytes, 272);
        assert_eq!(set.outputs.bytes, 3 * bytes(enlarged));
    }
}

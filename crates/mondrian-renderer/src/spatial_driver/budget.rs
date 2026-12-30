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

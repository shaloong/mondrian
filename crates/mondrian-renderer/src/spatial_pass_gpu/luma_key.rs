//! The selection kernel is shared by the inline branch and the typed DAG.
use super::{compute::ImageCompute, EffectSpatialGpu};
use crate::gpu_command::GpuCommandEncoder;

impl EffectSpatialGpu {
    pub(super) fn record_luma_key(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        prepared: mondrian_effects::LumaKeyMattePrepared,
        apply_inverted: Option<bool>,
    ) {
        let pipeline = self.luma_key.get_or_init(|| {
            ImageCompute::new(
                device,
                "mondrian.effect-matte.luma-key",
                include_str!("luma_key.wgsl"),
                "luma_key",
            )
        });
        let group = pipeline.bind(
            device,
            &source.create_view(&Default::default()),
            &destination.create_view(&Default::default()),
            &prepared.gpu_controls(apply_inverted),
        );
        pipeline.dispatch(
            encoder,
            &group,
            source.width().div_ceil(16),
            source.height().div_ceil(16),
        );
    }
}

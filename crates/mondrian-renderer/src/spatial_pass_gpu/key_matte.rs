//! Typed selection dispatch shared by closed image chains, mixed execution and time sampling.

use super::{compute::ImageCompute, EffectSpatialGpu, EffectSpatialGpuError};
use crate::gpu_command::GpuCommandEncoder;
use mondrian_effects::GpuMatteSelection;

impl EffectSpatialGpu {
    /// `None` writes AlphaMask. A closed, unfiltered Mask(Add) can instead
    /// consume the selection here, preserving RGB and applying coverage once.
    pub(crate) fn record_key_matte(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        producer: &GpuMatteSelection,
        apply_inverted: Option<bool>,
    ) -> Result<(), EffectSpatialGpuError> {
        if source == destination
            || source.size() != destination.size()
            || source.format() != wgpu::TextureFormat::Rgba32Float
            || destination.format() != source.format()
            || !source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !destination.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
        {
            return Err(EffectSpatialGpuError::UnsupportedPass("key_matte_raster"));
        }
        let controls = match producer {
            GpuMatteSelection::ChromaKey(keyer) => keyer.gpu_controls(apply_inverted),
            GpuMatteSelection::ChromaKeyWorkbook(keyer) => keyer.gpu_controls(apply_inverted),
            GpuMatteSelection::QualifierKeyer(keyer) => {
                return self.qualifier_keyer.record(
                    device,
                    encoder,
                    source,
                    destination,
                    keyer,
                    apply_inverted,
                );
            }
            GpuMatteSelection::LumaKey(prepared) => {
                self.record_luma_key(
                    device,
                    encoder,
                    source,
                    destination,
                    *prepared,
                    apply_inverted,
                );
                return Ok(());
            }
        };
        let kernel = self.chroma_key.get_or_init(|| {
            ImageCompute::new(
                device,
                "mondrian.effect-spatial.chroma-key",
                include_str!("chroma_key.wgsl"),
                "chroma_key",
            )
        });
        let group = kernel.bind(
            device,
            &source.create_view(&Default::default()),
            &destination.create_view(&Default::default()),
            &controls,
        );
        kernel.dispatch(
            encoder,
            &group,
            source.width().div_ceil(16),
            source.height().div_ceil(16),
        );
        Ok(())
    }
}

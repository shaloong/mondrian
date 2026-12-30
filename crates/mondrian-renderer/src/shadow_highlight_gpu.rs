//! Sliding repeat-edge means and recovery from a bounded histogram window.
use crate::{
    gpu_command::GpuCommandEncoder,
    histogram_gpu::{self, Budget, HistogramGpu, HistogramSettings, Window},
    spatial_pass_gpu::{EffectSpatialGpuError, ScratchImageCompute},
};
use mondrian_effects::{EffectFrameExtent, ShadowHighlightGrade};
use std::sync::OnceLock;

const LABEL: &str = "mondrian.shadow-highlight";
type Controls = [[f32; 4]; 5];
const UNIFORM_BYTES: u64 = size_of::<Controls>() as u64;
const TILE_BYTES: u32 = 8 * (256 + 2 * 100 + 1) * 4;
const SHADER: &str = concat!(
    include_str!("float_pair.wgsl"),
    include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
    include_str!("histogram.wgsl"),
    include_str!("shadow_highlight.wgsl"),
);

pub(crate) fn budget(
    grade: &ShadowHighlightGrade,
    extent: EffectFrameExtent,
    len: usize,
    limits: &wgpu::Limits,
) -> Option<Budget> {
    let auto = grade.parameters().auto_amounts;
    if !histogram_gpu::fits(extent, len, limits)
        || (!auto && len != 1)
        || limits.max_bindings_per_bind_group < 5
        || limits.max_storage_textures_per_shader_stage < 1
        || limits.max_sampled_textures_per_shader_stage < 2
        || limits.max_uniform_buffer_binding_size < UNIFORM_BYTES
        || limits.max_compute_workgroup_storage_size < TILE_BYTES
        || limits.max_compute_workgroups_per_dimension < extent.height().div_ceil(8)
    {
        return None;
    }
    let pixels = u64::from(extent.width()) * u64::from(extent.height());
    // The current frame's mass and horizontal dispatch reuse one binding.
    // Vertical mapping reads its own second input and has a separate uniform.
    Some(Budget {
        bytes: histogram_gpu::scratch_bytes(len) + 16 * pixels + UNIFORM_BYTES * (len as u64 + 1),
        textures: 1,
        draws: histogram_gpu::dispatches(len) + 2 + if auto { len as u32 } else { 0 },
    })
}

#[derive(Default)]
pub(crate) struct ShadowHighlightGpu(OnceLock<ScratchImageCompute<Controls, 3, 2>>);

impl ShadowHighlightGpu {
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        histogram: &HistogramGpu,
        window: Window<'_>,
        grade: &ShadowHighlightGrade,
    ) -> Result<(), EffectSpatialGpuError> {
        let Window { frames, current, output } = window;
        let size = output.size();
        let extent = EffectFrameExtent::new(size.width, size.height);
        let p = grade.parameters();
        budget(grade, extent, frames.len(), &device.limits()).ok_or(
            EffectSpatialGpuError::UnsupportedPass("shadow_highlight_limits"),
        )?;
        let kernels = self.0.get_or_init(|| {
            ScratchImageCompute::new(device, LABEL, SHADER, ["masses", "horizontal", "vertical"])
        });
        let stats = histogram.record(
            device,
            encoder,
            frames,
            current,
            HistogramSettings {
                trim_black: p.black_clip,
                trim_white: p.white_clip,
                scene_detection: p.scene_detection,
                luma: Some(grade.luminance_coefficients()),
            },
        );
        let plane = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(LABEL),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let plane = plane.create_view(&Default::default());
        let main = frames[current].create_view(&Default::default());
        for (slot, frame) in frames.iter().enumerate() {
            let source = frame.create_view(&Default::default());
            let group = kernels.bind(
                device,
                [&source, &source],
                &plane,
                &grade.gpu_controls(slot),
                &stats.buffer,
            );
            if p.auto_amounts {
                kernels.dispatch(
                    encoder,
                    &group,
                    0,
                    size.width.div_ceil(64),
                    size.height.div_ceil(64),
                );
            }
            if slot == current {
                kernels.dispatch(
                    encoder,
                    &group,
                    1,
                    size.width.div_ceil(256),
                    size.height.div_ceil(8),
                );
            }
        }
        let out = output.create_view(&Default::default());
        let group = kernels.bind(
            device,
            [&main, &plane],
            &out,
            &grade.gpu_controls(current),
            &stats.buffer,
        );
        kernels.dispatch(
            encoder,
            &group,
            2,
            size.width.div_ceil(64),
            size.height.div_ceil(64),
        );
        Ok(())
    }
}

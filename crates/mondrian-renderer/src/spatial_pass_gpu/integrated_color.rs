//! A direct-to-output grading chain. The last pass can sample the source,
//! a colour intermediate and a refined single-channel matte.
use super::EffectSpatialGpuError;
use crate::{
    dual_texture_pass::{mask_bytes, mask_texture, TexturePass},
    gpu_command::GpuCommandEncoder,
};
use mondrian_effects::{
    integrated_color::{ColorGradeControls, ColorGradePlan},
    IntegratedColorGrade,
};
use std::sync::OnceLock;
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.integrated-color";
const CONTROL_BYTES: u64 = size_of::<ColorGradeControls>() as u64;
const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
const SHADER: &str = concat!(
    include_str!("../raster_pattern.wgsl"),
    "\n",
    include_str!("../float_pair.wgsl"),
    "\n",
    include_str!("../masked_box_blur.wgsl"),
    "\n",
    include_str!("integrated_color.wgsl"),
);

type Pipeline = OnceLock<TexturePass<3>>;

#[derive(Default)]
pub(crate) struct IntegratedColorGpu {
    module: OnceLock<wgpu::ShaderModule>,
    before: Pipeline,
    pre: Pipeline,
    raw: Pipeline,
    median: Pipeline,
    horizontal: Pipeline,
    vertical: Pipeline,
    finish: Pipeline,
}

impl IntegratedColorGpu {
    pub(crate) fn scratch_textures(plan: ColorGradePlan) -> u64 {
        u64::from(plan.creative || plan.materialize()) + 2 * u64::from(plan.refine())
    }

    /// The driver charges source and destination separately.
    pub(crate) fn scratch_bytes(plan: ColorGradePlan, size: [u32; 2]) -> u64 {
        let planes =
            4 * u64::from(plan.creative || plan.materialize()) + 2 * u64::from(plan.refine());
        mask_bytes(size).saturating_mul(planes).saturating_add(CONTROL_BYTES)
    }

    pub(super) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        grade: &IntegratedColorGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) -> Result<(), EffectSpatialGpuError> {
        let size = [source.width(), source.height()];
        let plan = grade.device_plan();
        if source == destination
            || source.size() != destination.size()
            || source.format() != COLOR
            || destination.format() != COLOR
            || !source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !destination.usage().contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
            || (plan.creative
                && plan.materialize()
                && !destination.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING))
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "integrated_color_bindings",
            ));
        }
        let shader = self.module.get_or_init(|| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(LABEL),
                source: wgpu::ShaderSource::Wgsl(SHADER.into()),
            })
        });
        let controls = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytemuck::bytes_of(&grade.gpu_controls()),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let mut draw = |cache: &Pipeline,
                        fragment: &'static str,
                        middle: &wgpu::Texture,
                        selection: &wgpu::Texture,
                        output: &wgpu::Texture| {
            let pass = cache.get_or_init(|| {
                TexturePass::from_module(
                    device,
                    fragment,
                    shader,
                    fragment,
                    output.format(),
                    CONTROL_BYTES,
                )
            });
            pass.draw_bound(
                device,
                encoder,
                [source, middle, selection],
                output,
                &controls,
            );
        };

        let temporary = (plan.creative || plan.materialize()).then(|| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(LABEL),
                size: source.size(),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: COLOR,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
        });
        let middle = temporary.as_ref().unwrap_or(source);
        if plan.creative {
            // The output is free until the final pass. Stage its input there
            // when the next pass will move the result to the private plane.
            let before = if plan.materialize() {
                destination
            } else {
                middle
            };
            draw(&self.before, "grade_before", source, source, before);
        }
        if plan.materialize() {
            let before = if plan.creative { destination } else { source };
            draw(&self.pre, "grade_pre", before, source, middle);
        }
        if plan.refine() {
            let a = mask_texture(device, size, "grade.mask.a");
            let b = mask_texture(device, size, "grade.mask.b");
            let (mut current, mut other) = (&a, &b);
            draw(&self.raw, "grade_key", middle, source, current);
            if plan.median {
                draw(&self.median, "grade_median", middle, current, other);
                std::mem::swap(&mut current, &mut other);
            }
            if plan.radius > 0 {
                draw(&self.horizontal, "grade_horizontal", middle, current, other);
                draw(&self.vertical, "grade_vertical", middle, other, current);
            }
            draw(&self.finish, "grade_finish", middle, current, destination);
        } else {
            draw(&self.finish, "grade_finish", middle, source, destination);
        }
        Ok(())
    }
}

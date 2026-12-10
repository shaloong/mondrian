use crate::{
    gpu_command::GpuCommandEncoder,
    ocio_gpu::{
        OcioGpuWgpuRenderPassRecorder, OcioGpuWgpuRenderPassTarget, OcioGpuWgpuWrapperBindGroup,
    },
    GpuColorFrameWgpuResource, OcioGpuShaderCache, OcioGpuShaderRequest,
    OcioGpuWgpuBackendObjectRuntime, OcioGpuWgpuBackendPrepRuntime, OcioGpuWgpuColorTargetFormat,
    OcioGpuWgpuPreparedBackendObjects,
};
use mondrian_effects::PreparedOcioColorSpaceTransform;
use std::sync::Arc;

/// Device-owned OCIO objects for authored color conversion stages.
#[derive(Default)]
pub(crate) struct OcioEffectGpu {
    shaders: OcioGpuShaderCache,
    pipelines: OcioGpuWgpuBackendPrepRuntime,
    objects: OcioGpuWgpuBackendObjectRuntime,
    sampler: Option<wgpu::Sampler>,
}

pub(crate) struct OcioEffectGpuTargets<'a> {
    pub input: &'a wgpu::TextureView,
    pub intermediate: Option<&'a GpuColorFrameWgpuResource>,
    pub output: &'a wgpu::TextureView,
}

impl OcioEffectGpu {
    pub(crate) fn record(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut dyn GpuCommandEncoder,
        route: &PreparedOcioColorSpaceTransform,
        targets: OcioEffectGpuTargets<'_>,
    ) -> Result<(), String> {
        let mut passes = route.passes();
        let first = self.prepare(device, queue, passes.next().expect("authored OCIO route"))?;
        let last = passes
            .next()
            .map(|transform| self.prepare(device, queue, transform))
            .transpose()?;
        let sampler = self.sampler.get_or_insert_with(|| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("ocio-effect-nearest"),
                ..Default::default()
            })
        });
        let input =
            first
                .wrapper_input_layout
                .prepare_bind_group_for_view(device, targets.input, sampler);
        match (last, targets.intermediate) {
            (Some(last), Some(intermediate)) => {
                let named_input =
                    last.wrapper_input_layout.prepare_cached_bind_group(device, intermediate);
                record_pass(encoder, &first, &input, &intermediate.texture_view)?;
                record_pass(encoder, &last, &named_input, targets.output)
            }
            (None, None) => record_pass(encoder, &first, &input, targets.output),
            _ => Err("named OCIO route has mismatched intermediate texture".to_owned()),
        }
    }

    fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        transform: &Arc<mondrian_core::OcioNamedColorSpaceTransform>,
    ) -> Result<Arc<OcioGpuWgpuPreparedBackendObjects>, String> {
        let shader = self
            .shaders
            .get_or_extract(OcioGpuShaderRequest::NamedColorSpace {
                transform: Arc::clone(transform),
                language: mondrian_core::GpuLanguage::Glsl4_0,
            })
            .map_err(|error| format!("{error:?}"))?;
        let pipeline = self
            .pipelines
            .prepare_static_pipeline(&shader, OcioGpuWgpuColorTargetFormat::Rgba32Float)
            .map_err(|error| format!("{error:?}"))?;
        self.objects
            .prepare_backend_objects(device, queue, &shader, &pipeline)
            .map_err(|error| format!("{error:?}"))
    }
}

fn record_pass(
    encoder: &mut dyn GpuCommandEncoder,
    objects: &OcioGpuWgpuPreparedBackendObjects,
    input: &OcioGpuWgpuWrapperBindGroup,
    view: &wgpu::TextureView,
) -> Result<(), String> {
    OcioGpuWgpuRenderPassRecorder::record(
        encoder,
        &objects.pass_node,
        &objects.render_pipeline,
        &objects.ocio_bind_group,
        input,
        OcioGpuWgpuRenderPassTarget::for_plan(
            &objects.pass_node,
            OcioGpuWgpuColorTargetFormat::Rgba32Float,
            view,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        ),
    )
    .map_err(|error| format!("{error:?}"))
}

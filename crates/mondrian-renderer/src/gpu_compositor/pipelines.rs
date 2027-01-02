//! Per-compositor variants of the same layer operation. A plain composite
//! never compiles the point interpreter. Different blend targets use the same
//! program but require distinct entry points and fixed-function blend states.

use super::{
    product_gpu_working_texture_format, GpuFrameCompositor, GPU_COMPOSITOR_SHADER,
    GPU_GRADE_SHADER, GPU_PLAIN_SHADER,
};
use mondrian_effects::EffectGpuPointOp;
use std::sync::OnceLock;

#[derive(Default)]
pub(super) struct LayerProgram {
    shader: OnceLock<wgpu::ShaderModule>,
    over: OnceLock<wgpu::RenderPipeline>,
    opaque_normal: OnceLock<wgpu::RenderPipeline>,
    solid_stack: OnceLock<wgpu::RenderPipeline>,
    seeded_normal: OnceLock<wgpu::RenderPipeline>,
}

#[derive(Clone, Copy)]
pub(super) enum LayerPass {
    Over,
    OpaqueNormal,
    SeededNormal,
    SolidStack,
    AdjustmentMix,
}

// Keep one bounded lazy variant for short, texture-independent grades.
// Mixed plans keep their authored order in the complete interpreter.
pub(super) fn grade_only(op: &EffectGpuPointOp) -> bool {
    matches!(
        op,
        EffectGpuPointOp::ColorAdjust { .. }
            | EffectGpuPointOp::ExposureGrade { .. }
            | EffectGpuPointOp::WhiteBalance { .. }
            | EffectGpuPointOp::Primaries { .. }
            | EffectGpuPointOp::AscCdl { .. }
            | EffectGpuPointOp::Grain { .. }
            | EffectGpuPointOp::Vignette { .. }
            | EffectGpuPointOp::BrightnessContrast { .. }
            | EffectGpuPointOp::Invert { flags: 0 | 1, .. }
    )
}

impl GpuFrameCompositor {
    pub(super) fn layer_pipeline(
        &self,
        device: &wgpu::Device,
        pass: LayerPass,
        operations: &[EffectGpuPointOp],
    ) -> &wgpu::RenderPipeline {
        let (program, program_name, source) = if matches!(pass, LayerPass::SolidStack) {
            (&self.grade, "grade", GPU_GRADE_SHADER)
        } else if operations.is_empty() {
            (&self.plain, "plain", GPU_PLAIN_SHADER)
        } else if operations.iter().all(grade_only) {
            (&self.grade, "grade", GPU_GRADE_SHADER)
        } else {
            (&self.fused, "fused", GPU_COMPOSITOR_SHADER)
        };
        let (slot, entry_point, blend) = match pass {
            LayerPass::Over => (&program.over, "fs_main", None),
            LayerPass::OpaqueNormal => (
                &program.opaque_normal,
                "fs_opaque_normal",
                Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::SrcAlpha,
                        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::One,
                        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                        operation: wgpu::BlendOperation::Add,
                    },
                }),
            ),
            LayerPass::SolidStack => (&program.solid_stack, "fs_solid_stack", None),
            LayerPass::SeededNormal => (&program.seeded_normal, "fs_normal_over_opaque_base", None),
            LayerPass::AdjustmentMix => {
                debug_assert!(operations.is_empty());
                return self.adjustment_mix_pipeline(device);
            }
        };
        slot.get_or_init(|| {
            let shader = program.shader.get_or_init(|| {
                device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some(&format!("mondrian_gpu_working_compositor_{program_name}")),
                    source: wgpu::ShaderSource::Wgsl(source.into()),
                })
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(&format!(
                    "mondrian_gpu_working_compositor_{program_name}_{entry_point}"
                )),
                layout: Some(&self.pipeline_layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some(entry_point),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: product_gpu_working_texture_format().to_wgpu(),
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    ..wgpu::PrimitiveState::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_programs_compile_only_the_selected_interpreter_and_blend_target() {
        let context = pollster::block_on(crate::GpuContext::new()).expect("compositing GPU");
        let device = &context.device;
        let compositor = GpuFrameCompositor::new(device).unwrap();
        assert!(compositor.plain.shader.get().is_none());
        assert!(compositor.fused.shader.get().is_none());
        let over = compositor.layer_pipeline(device, LayerPass::Over, &[]);
        assert!(std::ptr::eq(
            over,
            compositor.layer_pipeline(device, LayerPass::Over, &[])
        ));
        assert!(compositor.plain.shader.get().is_some());
        assert!(compositor.plain.opaque_normal.get().is_none());
        assert!(compositor.plain.seeded_normal.get().is_none());
        assert!(compositor.fused.shader.get().is_none());
        assert!(compositor.grade.shader.get().is_none());
        let grade =
            [EffectGpuPointOp::Invert { color_mask: 7, flags: 0, blend_with_original: 0.0 }];
        compositor.layer_pipeline(device, LayerPass::Over, &grade);
        assert!(compositor.grade.shader.get().is_some());
        assert!(compositor.fused.shader.get().is_none());
        let ops = [
            grade[0].clone(),
            EffectGpuPointOp::Invert { color_mask: 0, flags: 2, blend_with_original: 0.0 },
        ];
        for target in [
            LayerPass::Over,
            LayerPass::OpaqueNormal,
            LayerPass::SeededNormal,
        ] {
            compositor.layer_pipeline(device, target, &[]);
            compositor.layer_pipeline(device, target, &grade);
            compositor.layer_pipeline(device, target, &ops);
        }
        assert!(compositor.fused.shader.get().is_some());
        assert!(compositor.adjustment_mix_pipeline.get().is_none());
    }
}

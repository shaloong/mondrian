use super::*;
use mondrian_effects::{SimpleWireRemovalGrade, SimpleWireRemovalStyle as Style};

#[test]
fn gpu_simple_wire_removal_resolves_soft_edges_mirror_ties_and_hidden_rgb() {
    let parity = super::remap_parity::RemapParity::new();
    for style in [Style::Fade, Style::Displace, Style::DisplaceHorizontal] {
        for (width, height, a, b, thickness, slope, mirror) in [
            (1, 1, [0., 0.], [0., 1.], 2., 0., 1.),
            (1, 67, [0., 2.], [1., 12.], 4.5, 1., 0.25),
            (63, 1, [0., 0.], [1., 0.], 0.5, 0., 1.),
            (81, 67, [3.25, 0.], [15.5, 10.], 7.75, 0.8, 0.5),
            (64, 73, [14., 5.], [14., 0.], 4., 0., 1.),
            (
                113,
                89,
                [-999_999., -999_998.],
                [999_998., 999_999.],
                100.,
                1.,
                0.,
            ),
            (8192, 13, [4103.125, 6.], [4115., 13.], 11.75, 0.75, 1.),
            (13, 8192, [1., 1.], [10., 8191.], 3.25, 0.00001, 0.5),
        ] {
            let grade =
                SimpleWireRemovalGrade::new(a, b, style, thickness, slope, mirror, 5).unwrap();
            parity.compare(
                &EffectGpuSpatialPass::SimpleWireRemoval { grade },
                width,
                height,
                |p, w, h| mondrian_effects::simple_wire_removal_frame_f32(p, w, h, grade),
            );
        }
    }
}

#[test]
fn gpu_simple_wire_removal_cannot_route_frame_offset_as_a_single_frame() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for wire guards");
    let executor = EffectSpatialGpu::new(&context.device);
    let grade =
        SimpleWireRemovalGrade::new([1., 3.], [1., 0.], Style::FrameOffset, 3., 0.5, 0.25, -1)
            .unwrap();
    let source = upload(&context, &[[1.; 4]; 12], 4, 3);
    let sample = upload(&context, &[[0.; 4]; 9], 3, 3);
    let output = scratch(&context, 4, 3, 1);
    let mut encoder = context.device.create_command_encoder(&Default::default());
    let pass = EffectGpuSpatialPass::SimpleWireRemoval { grade };
    assert!(matches!(
        executor.record(&context.device, &mut encoder, &pass, &source, &output, 4, 3),
        Err(EffectSpatialGpuError::UnsupportedPass(
            "simple_wire_removal_missing_sample"
        ))
    ));
    assert!(matches!(
        executor.record_auxiliary(
            &context.device,
            &mut encoder,
            &pass,
            &source,
            &sample,
            &output[0],
            &[],
            mondrian_effects::IDENTITY_AFFINE
        ),
        Err(EffectSpatialGpuError::UnsupportedPass(
            "simple_wire_removal_texture_format"
        ))
    ));
}

use super::*;
use mondrian_effects::{
    EffectRenderOp, InvertChannels, PolarConversion, PolarCoordinatesGrade, PolarInterpolation,
};

#[test]
fn spatial_chain_polar_coordinates_admits_both_directions_without_extra_textures() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for polar coordinates");
    for (conversion, bytes) in [
        (PolarConversion::RectToPolar, 32772),
        (PolarConversion::PolarToRect, 131084),
    ] {
        for interpolation in [PolarInterpolation::Nearest, PolarInterpolation::Bilinear] {
            let grade = PolarCoordinatesGrade::new(conversion, interpolation);
            for (w, h) in [(129, 81), (128, 84), (8192, 13), (19, 8192)] {
                super::spatial_parity::compare(
                    &context,
                    EffectFrameExtent::new(w, h),
                    EffectRenderOp::PolarCoordinates { grade },
                    1,
                    true,
                    |dci| {
                        assert_eq!(dci.spatial_passes, 1);
                        assert_eq!(dci.scratch_bytes, bytes);
                    },
                );
            }
        }
    }
}

#[test]
fn spatial_chain_polar_coordinates_preserves_surrounding_point_stages() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for polar_coordinates");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::PolarCoordinates {
            grade: PolarCoordinatesGrade::new(
                PolarConversion::PolarToRect,
                PolarInterpolation::Bilinear,
            ),
        },
        EffectRenderOp::Invert {
            channels: InvertChannels::Rgb,
            blend_with_original: 0.25,
        },
    ];
    super::spatial_parity::compare_graph(
        &context,
        EffectFrameExtent::new(183, 113),
        &ops,
        1,
        true,
        |plan| {
            assert_eq!(plan.point_stages, 2);
            assert_eq!(plan.spatial_passes, 1);
        },
    );
}

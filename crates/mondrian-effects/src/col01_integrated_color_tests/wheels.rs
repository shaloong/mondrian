//! Integrated palette graph placement, authoring and replay.
use super::*;

#[test]
fn hdr_wheels_are_one_point_op_with_independent_white_and_animated_exposure() {
    let mut effect = fresh_node(&[
        ("basic_enabled", PropertyValue::Bool(false)),
        ("wheels_hdr_white", float(250.)),
        ("hdr_range", float(150.)),
        ("shadow_wheel", color(0.5, 0.5, 0.5, 0.)),
    ]);
    for (frame, ev) in [(0, 0.), (10, 2.)] {
        effect
            .properties
            .set_keyframe(
                &path("specular_exposure"),
                Keyframe::linear(tt(frame), float(ev)),
            )
            .unwrap();
    }
    validate_prepared(&effect).unwrap();
    assert_eq!(signature(&effect), signature(&fresh_node(&[])));
    let pixels = [
        [1., 1., 1., 1.],
        [2.5, 2.5, 2.5, 0.5],
        [4., 4., 4., 0.5],
        [0.; 4],
    ];
    for space in WORKING_SPACES {
        let graph =
            compile_clip_effect_graph(std::slice::from_ref(&effect), &[], tt(5), space).unwrap();
        let plan =
            lower_effect_graph_to_gpu_plan(&graph).expect("the palette alone is point-local");
        let [crate::EffectGpuPointOp::HdrGrading { grade }] = plan.operations() else {
            panic!("expected just one HDR table")
        };
        assert_eq!(
            grade.luminance_coefficients(),
            space.luminance_coefficients()
        );
        assert!(grade.luminance_anchors().is_some());
        let mid = run_frame_in(&effect, &pixels, 4, 1, tt(5), space);
        assert_eq!(mid[0], pixels[0]);
        assert!((mid[1][0] - 2.5).abs() < 1e-5);
        assert!((mid[2][0] - 8.).abs() < 1e-5);
        assert_eq!(mid[2][3], 0.5);
        assert_eq!(mid[3], pixels[3]);
        let end = run_frame_in(&effect, &pixels, 4, 1, tt(10), space);
        assert!((end[2][0] - 16.).abs() < 1e-5);
        assert_ne!(graph.signature_hash(), signature_in(&effect, tt(10), space));
        for key in ["wheels_hdr_white", "hdr_range"] {
            let mut moved = effect.clone();
            moved.set_static_value_by_parameter(&id(key), float(600.)).unwrap();
            assert_ne!(graph.signature_hash(), signature_in(&moved, tt(5), space));
            let shifted = run_frame_in(&moved, &pixels, 4, 1, tt(5), space);
            assert!(shifted[2][0] < mid[2][0], "{key}");
        }
    }
}

#[test]
fn hdr_wheels_share_one_fused_stage_with_curves_between_creative_and_selective_grading() {
    use crate::{
        EffectGpuPointOp as Point, EffectGpuSpatialPass as Spatial, EffectGpuStage as Stage,
    };
    let parts = [
        vec![
            ("exposure", float(-0.3)),
            ("creative_saturation", float(112.)),
        ],
        vec![(
            "hue_vs_saturation",
            PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.67).unwrap()),
        )],
        vec![
            ("midtone_wheel", color(1., 0.2, 0.5, 1.)),
            ("highlight_exposure", float(0.7)),
        ],
        vec![
            ("hsl_correction_saturation", float(78.)),
            ("vignette_amount", float(-1.)),
        ],
    ];
    let effect = fresh_node(&parts.iter().flatten().cloned().collect::<Vec<_>>());
    let graph = compile_clip_effect_graph(std::slice::from_ref(&effect), &[], tt(0), WS).unwrap();
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [Stage::Spatial { pass: Spatial::IntegratedColor { .. }, .. }, Stage::PointOps { operations, .. }, Stage::Spatial { pass: Spatial::IntegratedColor { .. }, .. }] =
        pipeline.stages()
    else {
        panic!("expected a single fused point stage between two grades")
    };
    assert!(matches!(
        operations.as_slice(),
        [Point::ColorCurves { .. }, Point::HdrGrading { .. }]
    ));
    let pixels = [
        [0.9, 0.25, 0.12, 1.],
        [0.21, 0.13, 0.45, 0.5],
        [1.4, 1.1, 0.93, 1.],
        [0.; 4],
    ];
    let sequential = |order: [usize; 4]| {
        order.into_iter().fold(pixels.to_vec(), |input, index| {
            run_frame(&fresh_node(&parts[index]), &input, 4, 1, tt(0))
        })
    };
    let actual = run_frame(&effect, &pixels, 4, 1, tt(0));
    assert_eq!(actual, sequential([0, 1, 2, 3]));
    assert_ne!(actual, sequential([0, 2, 1, 3]));
    assert_ne!(actual, sequential([0, 1, 3, 2]));
}

#[test]
fn hdr_wheels_reject_invalid_persisted_values_even_with_the_section_off() {
    let inactive = fresh_node(&[("wheels_enabled", PropertyValue::Bool(false))]);
    for (parameter, value) in [
        ("wheels_hdr_white", float(99.)),
        ("hdr_range", float(10_001.)),
        ("shadow_exposure", float(-4.1)),
        ("specular_exposure", float(4.1)),
        ("midtone_wheel", color(0.2, 1.2, 0.5, 1.)),
    ] {
        let broken = replace(&inactive, parameter, serde_json::to_value(value).unwrap());
        assert_bad_bag(
            &broken,
            IntegratedColorError::OutOfRange { parameter },
            parameter,
            "HDR wheel",
        );
    }
}

#[test]
fn hdr_wheels_animate_without_the_curve_stage_and_ignore_swatch_alpha() {
    let mut node = fresh_node(&[
        ("curves_enabled", PropertyValue::Bool(false)),
        (
            "hue_vs_saturation",
            PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.9).unwrap()),
        ),
    ]);
    for (frame, value) in [(0, color(1., 1., 1., 1.)), (10, color(1., 0., 0., 0.))] {
        node.properties
            .set_keyframe(&path("midtone_wheel"), Keyframe::linear(tt(frame), value))
            .unwrap();
    }
    let pixels = [[0.18, 0.18, 0.18, 0.25], [0.18, 0.18, 0.18, 0.]];
    assert_eq!(run_frame(&node, &pixels, 2, 1, tt(0)), pixels);
    let mid = run_frame(&node, &pixels, 2, 1, tt(5));
    let end = run_frame(&node, &pixels, 2, 1, tt(10));
    assert!(mid[0][0] > pixels[0][0] && mid[0][0] < end[0][0]);
    assert!((end[0][0] / end[0][1] - 2.).abs() < 1e-5);
    assert_eq!(end[0][3], 0.25);
    assert_eq!(end[1], pixels[1]);
    let opaque = fresh_node(&[("midtone_wheel", color(1., 0., 0., 1.))]);
    assert_eq!(signature_in(&node, tt(10), WS), signature(&opaque));
    assert_eq!(run_frame(&opaque, &pixels, 2, 1, tt(0)), end);
}

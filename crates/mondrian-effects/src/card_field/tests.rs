use super::*;
use crate::{AuxiliaryPolicy, EffectColorDomain, EffectValueFormat, EffectWorkingPrecision};
use mondrian_core::ColorFrameAlpha;

fn frame(w: u32, pixels: &[[f32; 4]]) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(w, pixels.len() as u32 / w),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    )
}
fn auxiliary(w: u32, pixels: &[[f32; 4]]) -> Option<AuxiliaryFloatFrame<'_>> {
    Some(AuxiliaryFloatFrame::new(
        frame(w, pixels),
        AuxiliaryPolicy::MATCH_PRIMARY,
    ))
}

#[test]
fn card_field_default_is_exact_and_invalid_input_does_not_become_a_fallback() {
    let grade = CardFieldGrade::new(Default::default()).unwrap();
    let pixels = [[1., 2., 3., 0.], [-1., 0.2, 2., 1e-6]];
    let primary = frame(2, &pixels);
    assert_eq!(
        card_field_frame_f32(primary, &[None; 3], &grade).unwrap(),
        pixels
    );
    assert!(card_field_frame_f32(primary, &[None; 2], &grade).is_err());
    assert_eq!(
        CardFieldGrade::new(CardFieldParameters { rows: 0, ..Default::default() }),
        Err(CardFieldError::Grid)
    );
    let mut p = CardFieldParameters::default();
    p.axes[0].offset = f32::NAN;
    assert_eq!(CardFieldGrade::new(p), Err(CardFieldError::Parameter));
    p.axes[0].offset = 0.;
    p.camera.focal_length = 0.;
    assert_eq!(CardFieldGrade::new(p), Err(CardFieldError::Scene));
}

#[test]
fn card_field_two_drivers_control_visibility_and_translucent_peels() {
    let primary = [[1., 0., 0., 0.5], [0., 0., 1., 1.]];
    let one = [[1., 0., 0., 1.], [0., 0., 0., 1.]];
    let two = [[0., 0., 0., 1.], [0., 0., 0., 0.]];
    let mut p = CardFieldParameters { rows: 1, columns: 2, ..Default::default() };
    p.axes[0].driver = CardDriver::Red1;
    p.axes[2].driver = CardDriver::Alpha2;
    p.camera.projection = CardProjection::Orthographic;
    for (z, expected) in [
        (0., [0.5, 0., 0.5, 1.]),
        (-1., [0.5, 0., 0.5, 1.]),
        (1., [0., 0., 1., 1.]),
    ] {
        p.axes[2].multiplier = z;
        let grade = CardFieldGrade::new(p).unwrap();
        let out = card_field_frame_f32(
            frame(2, &primary),
            &[None, auxiliary(2, &one), auxiliary(2, &two)],
            &grade,
        )
        .unwrap();
        assert_eq!(out[0], [0.; 4]);
        for (actual, target) in out[1].iter().zip(expected) {
            assert!((actual - target).abs() < 1e-5, "{z} {out:?}")
        }
    }
}

#[test]
fn card_field_negative_scale_and_back_facing_rotation_read_the_back_on_its_actual_grid() {
    let primary = [[1., 0., 0., 1.]; 32];
    let green = [[0., 2., -1., 0.25]; 3];
    for (scale, angle) in [(-1., 0.), (1., 180.)] {
        let mut p = CardFieldParameters { rows: 1, columns: 1, ..Default::default() };
        p.axes[6].offset = scale;
        p.axes[4].offset = angle;
        let grade = CardFieldGrade::new(p).unwrap();
        let out = card_field_frame_f32(
            frame(8, &primary),
            &[auxiliary(1, &green), None, None],
            &grade,
        )
        .unwrap();
        for px in out {
            for (a, b) in px.into_iter().zip(green[0]) {
                assert!((a - b).abs() < 1e-5)
            }
        }
    }
}

#[test]
fn card_field_degenerate_and_behind_camera_faces_are_empty() {
    let source = [[1., 0., 0., 1.]; 24];
    for i in 0..3 {
        let mut p = CardFieldParameters { rows: 1, columns: 1, ..Default::default() };
        match i {
            0 => p.axes[6].offset = 0.,
            1 => p.camera.distance = -2.,
            _ => {
                p.camera.projection = CardProjection::CornerPin;
                p.camera.corners[1] = p.camera.corners[0];
            }
        }
        let out = card_field_frame_f32(
            frame(6, &source),
            &[None; 3],
            &CardFieldGrade::new(p).unwrap(),
        )
        .unwrap();
        assert_eq!(out, [[0.; 4]; 24]);
    }
}

#[test]
fn card_field_working_set_matches_the_storage_layout_and_execution_is_cancellable() {
    let mut p = CardFieldParameters { rows: 1000, columns: 1000, ..Default::default() };
    p.axes[4].offset = 15.;
    let grade = CardFieldGrade::new(p).unwrap();
    let extent = EffectFrameExtent::new(4096, 2160);
    let c = grade.controls(extent, ImageSampling::UNIT_SQUARE, [None; 3]).unwrap();
    assert_eq!(c.cells(), 1_000_000);
    assert_eq!(
        grade.scratch_bytes(extent),
        Some(96_000_000 + 4 * c.head_count() as usize)
    );
    assert_eq!(size_of_val(c.uniform()), 512);
    let mut checks = 0;
    let result = apply_card_field_controlled(frame(1, &[[0.; 4]]), &[None; 3], &grade, &mut || {
        checks += 1;
        if checks == 3 {
            Err(crate::EffectFloatExecutionError::from(
                CardFieldError::Budget,
            ))
        } else {
            Ok(())
        }
    });
    assert!(result.is_err());
    assert_eq!(checks, 3);
}

#[test]
fn card_field_authoring_keeps_ordered_ports_time_and_animated_camera_state() {
    use crate::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        EffectGpuSpatialPass, EffectGpuStage, EffectNode, EffectType,
    };
    use mondrian_core::{
        automation::Keyframe, AssetId, PropertyValue, TimelineTime, VisualSourceReference,
        VisualSourceRetime, WorkingColorSpace,
    };
    let kind = EffectType::CardField;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    assert_eq!(effect.properties.iter().count(), 55);
    let mut set = |key: &str, value| {
        effect
            .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap()
    };
    for source in CardFieldSource::ALL {
        let retime = VisualSourceRetime {
            time_offset: TimelineTime::new(source as i64 - 1, 8).unwrap(),
            ..Default::default()
        };
        let reference = VisualSourceReference::Asset { asset_id: AssetId::new(), retime };
        set(source.key(), PropertyValue::VisualSource(reference));
    }
    set(
        "rotation_y_driver",
        PropertyValue::Enum("gradient_1_blue".into()),
    );
    set(
        "position_x_driver",
        PropertyValue::Enum("gradient_2_alpha".into()),
    );
    for (time, value) in [(TimelineTime::ZERO, 0.), (TimelineTime::ONE, 90.)] {
        effect
            .properties
            .set_keyframe(
                &kind.property_path("camera_z"),
                Keyframe::linear(time, PropertyValue::Float(value)),
            )
            .unwrap();
    }
    let restored: EffectNode =
        serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap();
    let graph = compile_clip_effect_graph(
        &[restored],
        &[],
        TimelineTime::new(1, 2).unwrap(),
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    assert_eq!(graph.auxiliary_inputs().len(), 3);
    for (i, spec) in graph.auxiliary_inputs().iter().enumerate() {
        assert_eq!(
            spec.time_offset(),
            TimelineTime::new(i as i64 - 1, 8).unwrap()
        );
    }
    let lowered = lower_effect_graph_to_gpu_pipeline(&graph)
        .unwrap()
        .with_image_sampling(ImageSampling::UNIT_SQUARE);
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::CardField { grade, slots, .. },
        ..
    }] = lowered.stages()
    else {
        panic!("missing card projection")
    };
    assert_eq!(slots.as_ref(), [Some(0), Some(1), Some(2)]);
    assert_eq!(grade.parameters().camera.rotation[2], 45.);
    assert_eq!(grade.parameters().axes[4].driver, CardDriver::Blue1);
    assert_eq!(grade.parameters().axes[0].driver, CardDriver::Alpha2);
}

#[test]
fn card_field_shared_asset_only_merges_ports_with_equal_sampling_roles() {
    use crate::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        AuxiliaryRole, EffectGpuSpatialPass, EffectGpuStage, EffectType,
    };
    use mondrian_core::{
        AssetId, PropertyValue, TimelineTime, VisualSourceReference, WorkingColorSpace,
    };
    let kind = EffectType::CardField;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    let source = VisualSourceReference::Asset {
        asset_id: AssetId::new(),
        retime: Default::default(),
    };
    for role in CardFieldSource::ALL {
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id(role.key()).unwrap(),
                PropertyValue::VisualSource(source),
            )
            .unwrap();
    }
    let graph = compile_clip_effect_graph(
        &[effect],
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let [back, map] = graph.auxiliary_inputs() else {
        panic!("back and gradient need distinct role declarations")
    };
    assert_eq!(back.role(), AuxiliaryRole::Layer);
    assert_eq!(map.role(), AuxiliaryRole::Map);
    let plan = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::CardField { slots, .. },
        ..
    }] = plan.stages()
    else {
        panic!("expected one card stage")
    };
    assert_eq!(slots.as_ref(), [Some(0), Some(1), Some(1)]);
}

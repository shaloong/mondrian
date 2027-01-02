use super::*;
use mondrian_core::automation::{Keyframe, PropertyHost, PropertyMutation};

fn sample(nodes: &[EffectNode], time: TimelineTime) -> VectorGroupTransform {
    validate_stack(nodes).unwrap();
    evaluate(
        nodes,
        time,
        Resolution { width: 720, height: 576 },
        SampleAspectRatio::new(2, 1).unwrap(),
    )
    .unwrap()
}

fn set(node: &mut EffectNode, key: &str, value: PropertyValue) {
    node.set_static_value_by_parameter(
        &builtin_parameter_id(&EffectType::VectorMotion, key),
        value,
    )
    .unwrap();
}

#[test]
fn vector_motion_round_trips_six_controls_and_keeps_the_locked_width() {
    let mut node = instantiate_effect_node(EffectType::VectorMotion).unwrap();
    assert_eq!(node.properties.iter().count(), 6);
    set(&mut node, "scale_width", PropertyValue::Float(-50.0));
    assert!(sample(std::slice::from_ref(&node), TimelineTime::ZERO).is_identity());
    for (time, x) in [(TimelineTime::ZERO, 0.25), (TimelineTime::ONE, 0.75)] {
        node.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: EffectType::VectorMotion.property_path("position"),
            keyframe: Keyframe::linear(time, PropertyValue::Vec2(glam::Vec2::new(x, 0.25))),
        })
        .unwrap();
    }
    set(&mut node, "rotation", PropertyValue::Float(90.0));
    set(
        &mut node,
        "anchor",
        PropertyValue::Vec2(glam::Vec2::new(0.0, 0.5)),
    );
    let mut reopened: EffectNode =
        serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
    set(&mut reopened, "uniform_scale", PropertyValue::Bool(false));
    let at = TimelineTime::new(1, 2).unwrap();
    assert_eq!(
        sample(std::slice::from_ref(&reopened), at).coefficients(),
        [0.0, -0.5, 504.0, -1.0, 0.0, 144.0]
    );
    set(&mut reopened, "scale", PropertyValue::Float(0.0));
    assert!(sample(&[reopened], at).is_empty());
}

#[test]
fn vector_motion_composes_in_author_order_and_rejects_unbounded_coordinates() {
    let mut slide = instantiate_effect_node(EffectType::VectorMotion).unwrap();
    let mut zoom = instantiate_effect_node(EffectType::VectorMotion).unwrap();
    set(
        &mut slide,
        "position",
        PropertyValue::Vec2(glam::Vec2::new(0.75, 0.5)),
    );
    set(&mut zoom, "scale", PropertyValue::Float(200.0));
    assert_eq!(
        sample(&[slide.clone(), zoom.clone()], TimelineTime::ZERO).coefficients()[2],
        0.0
    );
    assert_eq!(
        sample(&[zoom, slide.clone()], TimelineTime::ZERO).coefficients()[2],
        -180.0
    );
    assert!(slide
        .set_static_value_by_parameter(
            &builtin_parameter_id(&EffectType::VectorMotion, "position"),
            PropertyValue::Vec2(glam::Vec2::new(0.0, 101.0)),
        )
        .is_err());
}

#[test]
fn vector_motion_cannot_compile_into_an_ordinary_raster_graph() {
    let node = instantiate_effect_node(EffectType::VectorMotion).unwrap();
    let error = compile_clip_effect_graph(
        &[node],
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap_err();
    assert!(error.to_string().contains("title geometry"), "{error}");
    assert!(validate_stack(&[EffectNode::new(EffectType::VectorMotion)]).is_err());
    assert!(validate_stack(&[EffectNode::with_defaults(EffectType::Sharpen)]).is_err());
}

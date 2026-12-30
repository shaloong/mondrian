//! COL-21 White Balance workbook schema, compatibility, math and graph tests.

use std::collections::HashMap;

use crate::{
    apply_compiled_effect_graph_rgba_f32, build_effect_render_graph, compile_clip_effect_graph,
    compiled_effect_graph_supports_rgba_f32, EffectFloatFrameView, EffectFrameExtent,
    EffectGraphBuildError, EffectGraphNodeKind, EffectNode, EffectNodeExt, EffectProcessingBackend,
    EffectRenderGraph, EffectRenderOp, EffectType, EffectValueFormat, EffectWorkingPrecision,
    WhiteBalanceGrade, WhiteBalanceWorkbookGrade,
};
use mondrian_core::{
    automation::Keyframe, Color, ColorFrameAlpha, ImageSampling, ParameterUnit, PropertyValue,
    PropertyValueType, TimelineTime, WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("time")
}
fn path(p: &str) -> String {
    EffectType::WhiteBalance.property_path(p)
}
fn id(p: &str) -> mondrian_core::ParameterId {
    EffectType::WhiteBalance.parameter_id(p).expect("param id")
}
fn workbook(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::WhiteBalance);
    for (p, v) in params {
        effect.set_static_value_by_parameter(&id(p), v.clone()).expect("set");
    }
    effect
}
fn legacy_node() -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::WhiteBalance);
    effect.properties = crate::effect::legacy_white_balance_properties();
    for (p, v) in [("temperature", 0.5), ("tint", -0.25)] {
        effect
            .set_static_value_by_parameter(&id(p), PropertyValue::Float(v))
            .expect("legacy set");
    }
    effect
}
fn ops(graph: &EffectRenderGraph) -> Vec<&EffectRenderOp> {
    graph
        .nodes
        .iter()
        .filter_map(|n| match &n.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. } => Some(op),
            _ => None,
        })
        .collect()
}
fn grades(graph: &EffectRenderGraph) -> Vec<WhiteBalanceWorkbookGrade> {
    ops(graph)
        .into_iter()
        .filter_map(|op| match op {
            EffectRenderOp::WhiteBalanceWorkbook { grade } => Some(*grade),
            _ => None,
        })
        .collect()
}
fn build(effect: &EffectNode) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    build_effect_render_graph(std::slice::from_ref(effect), tt(0), WS)
}
fn signature(effect: &EffectNode) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], tt(0), WS)
        .expect("compile")
        .signature_hash()
}
fn invalid(error: &EffectGraphBuildError, needle: &str) {
    match error {
        EffectGraphBuildError::InvalidAuthorState { reason, .. } => {
            assert!(reason.contains(needle), "{reason:?} missing {needle}")
        }
        other => panic!("expected invalid author, got {other:?}"),
    }
}
fn remove(effect: &EffectNode, p: &str) -> EffectNode {
    let mut v = serde_json::to_value(effect).unwrap();
    let bag = v
        .get_mut("properties")
        .unwrap()
        .get_mut("properties")
        .unwrap()
        .as_object_mut()
        .unwrap();
    assert!(bag.remove(&path(p)).is_some());
    serde_json::from_value(v).unwrap()
}
fn replace(effect: &EffectNode, p: &str, value: serde_json::Value) -> EffectNode {
    let mut v = serde_json::to_value(effect).unwrap();
    let prop = v
        .get_mut("properties")
        .unwrap()
        .get_mut("properties")
        .unwrap()
        .get_mut(path(p))
        .unwrap()
        .as_object_mut()
        .unwrap();
    prop.insert("static_value".into(), value);
    serde_json::from_value(v).unwrap()
}
fn run(effect: &EffectNode, pixels: &[[f32; 4]], time: TimelineTime) -> Vec<[f32; 4]> {
    let c = compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, WS)
        .expect("compile run");
    assert!(compiled_effect_graph_supports_rgba_f32(&c));
    let v = EffectFloatFrameView::new(
        EffectFrameExtent::new(pixels.len() as u32, 1),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    );
    apply_compiled_effect_graph_rgba_f32(v, &c, 0)
        .expect("execute")
        .pixels()
        .to_vec()
}

#[test]
fn workbook_schema_has_four_controls_defaults_ranges_and_units() {
    let effect = EffectNode::with_defaults(EffectType::WhiteBalance);
    let props: HashMap<String, _> = effect
        .properties
        .iter()
        .map(|(_, p)| {
            (
                p.descriptor.schema.parameter_id.as_str().rsplit('.').next().unwrap().to_owned(),
                p.descriptor.clone(),
            )
        })
        .collect();
    assert_eq!(props.len(), 4);
    let mut ordered = effect.properties.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|(_, p)| p.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX));
    let names: Vec<_> = ordered
        .iter()
        .map(|(_, p)| {
            p.descriptor.schema.parameter_id.as_str().rsplit('.').next().unwrap().to_owned()
        })
        .collect();
    assert_eq!(names, ["temperature", "tint", "strength", "sample_color"]);
    for (name, default, min, max) in [
        ("temperature", 6500.0, 1000.0, 20_000.0),
        ("tint", 0.0, -150.0, 150.0),
        ("strength", 100.0, 0.0, 100.0),
    ] {
        let s = &props[name].schema;
        assert_eq!(s.value_type, PropertyValueType::Float);
        assert_eq!(s.default_value, PropertyValue::Float(default));
        assert!(s.is_animatable);
        assert_eq!(s.unit, ParameterUnit::Unitless);
        let c = s.numeric.as_ref().unwrap().first().unwrap();
        assert_eq!(
            (c.hard_range.min, c.hard_range.max, c.step),
            (min, max, Some(1.0))
        );
    }
    let s = &props["sample_color"].schema;
    assert_eq!(s.value_type, PropertyValueType::Color);
    assert_eq!(
        s.default_value,
        PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 })
    );
    assert!(s.is_animatable);
    for n in &names {
        assert_eq!(props[n].ui_metadata.group_name.as_deref(), Some("白平衡"));
    }
}

#[test]
fn default_workbook_is_identity_and_workbook_grade_uses_the_fused_matrix_with_shape_190() {
    let effect = workbook(&[]);
    assert!(
        grades(&build(&effect).unwrap()).is_empty(),
        "default 6500/0/100/white emits no op"
    );
    assert_eq!(
        run(&effect, &[[0.2, 0.4, 0.8, 0.5]], tt(0)),
        [[0.2, 0.4, 0.8, 0.5]]
    );
    let effect = workbook(&[("temperature", PropertyValue::Float(8000.0))]);
    let graph = build(&effect).unwrap();
    let gs = grades(&graph);
    assert_eq!(gs.len(), 1);
    assert_eq!(gs[0].temperature(), 8000.0);
    assert_eq!(gs[0].strength(), 100.0);
    assert!(ops(&graph).iter().all(|op| !matches!(op, EffectRenderOp::WhiteBalance { .. })));
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(ops(&graph).last().unwrap()),
        190
    );
    let compiled =
        compile_clip_effect_graph(std::slice::from_ref(&effect), &[], tt(0), WS).unwrap();
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());
    let plan = crate::lower_effect_graph_to_gpu_plan(&compiled).unwrap();
    let [crate::EffectGpuPointOp::WhiteBalance { grade }] = plan.operations() else {
        panic!("expected exactly one white balance transform");
    };
    assert_eq!(grade.matrix(), gs[0].matrix());
    let input = [[0.25, 0.5, 0.75, 1.0], [0.1, 0.2, 0.3, 0.5]];
    let out = run(&effect, &input, tt(0));
    for (o, i) in out.iter().zip(input) {
        let expected = gs[0].apply([i[0], i[1], i[2]]);
        for ch in 0..3 {
            assert!(
                (o[ch] - expected[ch]).abs() <= 1.0e-6,
                "pixel {i:?} -> {o:?}"
            );
        }
        assert_eq!(o[3].to_bits(), i[3].to_bits());
    }
}

#[test]
fn white_balance_fingerprint_includes_the_working_rgb_transform() {
    let compile = |space| {
        let grade = WhiteBalanceWorkbookGrade::new(3500., 50., 70., [0.8, 1., 0.7], space).unwrap();
        let mut builder = crate::EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::WhiteBalanceWorkbook { grade });
        let graph = crate::compile_reference_render_graph(builder.finish()).unwrap();
        (
            grade.matrix(),
            grade.semantic_fingerprint(),
            graph.semantic_fingerprint(),
        )
    };
    let reference = compile(WorkingColorSpace::LinearRec709);
    assert_eq!(reference, compile(WorkingColorSpace::LinearRec709));
    for space in [
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ] {
        let other = compile(space);
        assert_ne!(reference.0, other.0);
        assert_ne!(reference.1, other.1);
        assert_ne!(reference.2, other.2);
    }
}

#[test]
fn legacy_two_key_bag_keeps_old_grade_hash_gpu_and_prepared_schema() {
    let legacy = legacy_node();
    assert_eq!(legacy.properties.iter().count(), 2);
    let graph = build(&legacy).unwrap();
    assert!(grades(&graph).is_empty());
    let old = ops(&graph)
        .into_iter()
        .find_map(|op| match op {
            EffectRenderOp::WhiteBalance { grade } => Some(*grade),
            _ => None,
        })
        .expect("legacy WhiteBalance op");
    assert_eq!(old, WhiteBalanceGrade::new(0.5, -0.25, WS).unwrap());
    let compiled =
        compile_clip_effect_graph(std::slice::from_ref(&legacy), &[], tt(0), WS).unwrap();
    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());
    let p = crate::effect_definition(&EffectType::WhiteBalance).unwrap();
    crate::prepared::validate_effect_schema_in_project(&legacy, &p, None)
        .expect("frozen legacy validates");
    crate::prepared::validate_effect_schema_in_project(&workbook(&[]), &p, None)
        .expect("workbook validates");
}

#[test]
fn malformed_partial_mixed_and_out_of_range_workbook_values_fail_closed_with_endpoints() {
    let base = workbook(&[]);
    for p in ["temperature", "tint", "strength", "sample_color"] {
        invalid(
            &build(&remove(&base, p)).unwrap_err(),
            "exactly temperature, tint, strength and sample_color",
        );
    }
    // Adding the retired? no retired key here: any unexpected extra parameter is rejected.
    let cases = [
        (
            "temperature",
            serde_json::json!({"Float": 999.0}),
            "temperature",
        ),
        (
            "temperature",
            serde_json::json!({"Float": 20001.0}),
            "temperature",
        ),
        ("tint", serde_json::json!({"Float": -151.0}), "tint"),
        ("tint", serde_json::json!({"Float": 151.0}), "tint"),
        ("strength", serde_json::json!({"Float": -1.0}), "strength"),
        ("strength", serde_json::json!({"Float": 101.0}), "strength"),
        (
            "temperature",
            serde_json::json!({"Bool": true}),
            "temperature",
        ),
        (
            "sample_color",
            serde_json::json!({"Float": 1.0}),
            "sample_color",
        ),
    ];
    for (p, v, n) in cases {
        let e = build(&replace(&base, p, v)).unwrap_err();
        let reason = match &e {
            EffectGraphBuildError::InvalidAuthorState { reason, .. } => reason.to_ascii_lowercase(),
            _ => panic!("wrong error"),
        };
        assert!(reason.contains(n), "{reason:?}");
    }
    for (p, v) in [
        ("temperature", 1000.0),
        ("temperature", 20000.0),
        ("tint", -150.0),
        ("tint", 150.0),
        ("strength", 0.0),
        ("strength", 100.0),
    ] {
        assert!(
            build(&workbook(&[(p, PropertyValue::Float(v))])).is_ok(),
            "{p}={v}"
        );
    }
}

#[test]
fn math_directions_sample_strength_animation_and_fingerprint() {
    let white = [1.0, 1.0, 1.0];
    let default = WhiteBalanceWorkbookGrade::new(6500.0, 0.0, 100.0, white, WS).unwrap();
    assert!(default.is_identity());
    assert_eq!(
        default.matrix(),
        WhiteBalanceWorkbookGrade::identity().matrix()
    );
    let warm = WhiteBalanceWorkbookGrade::new(8000.0, 0.0, 100.0, white, WS).unwrap();
    let cool = WhiteBalanceWorkbookGrade::new(3200.0, 0.0, 100.0, white, WS).unwrap();
    let w = warm.apply(white);
    assert!(w[0] > w[2], "8000 K should warm neutral: {w:?}");
    let c = cool.apply(white);
    assert!(c[2] > c[0], "3200 K should cool neutral: {c:?}");
    let magenta = WhiteBalanceWorkbookGrade::new(6500.0, 150.0, 100.0, white, WS)
        .unwrap()
        .apply(white);
    assert!(
        magenta[1] < (magenta[0] + magenta[2]) * 0.5,
        "positive tint should move magenta: {magenta:?}"
    );
    let sample = [1.0, 0.6, 0.3];
    let neutralized = WhiteBalanceWorkbookGrade::new(6500.0, 0.0, 100.0, sample, WS)
        .unwrap()
        .apply(sample);
    assert!(
        (neutralized[0] - neutralized[1]).abs() < 0.03
            && (neutralized[1] - neutralized[2]).abs() < 0.03,
        "{neutralized:?}"
    );
    let full = warm.matrix();
    let half = WhiteBalanceWorkbookGrade::new(8000.0, 0.0, 50.0, white, WS).unwrap();
    for (index, (actual, full_value)) in
        half.matrix().iter().flatten().zip(full.iter().flatten()).enumerate()
    {
        let ident = if index / 3 == index % 3 { 1.0 } else { 0.0 };
        assert!((*actual - 0.5 * (ident + *full_value)).abs() <= 1.0e-6);
    }
    assert!(WhiteBalanceWorkbookGrade::new(8000.0, 0.0, 0.0, white, WS)
        .unwrap()
        .is_identity());
    assert_eq!(
        WhiteBalanceWorkbookGrade::new(8000.0, 0.0, 100.0, white, WS)
            .unwrap()
            .apply([0.2, 0.4, 0.8])
            .len(),
        3
    );
    assert_ne!(
        WhiteBalanceWorkbookGrade::new(8000.0, 0.0, 100.0, white, WorkingColorSpace::AcesCg)
            .unwrap()
            .matrix(),
        warm.matrix()
    );
    let base = workbook(&[]);
    let sig = signature(&base);
    let variants = [
        workbook(&[("temperature", PropertyValue::Float(8000.0))]),
        workbook(&[("tint", PropertyValue::Float(10.0))]),
        workbook(&[
            ("temperature", PropertyValue::Float(8000.0)),
            ("strength", PropertyValue::Float(50.0)),
        ]),
        workbook(&[(
            "sample_color",
            PropertyValue::Color(Color { r: 1.0, g: 0.8, b: 0.6, a: 1.0 }),
        )]),
    ];
    let mut changed = Vec::new();
    for e in variants {
        let v = signature(&e);
        assert_ne!(v, sig);
        changed.push(v);
    }
    changed.sort_unstable();
    changed.dedup();
    assert_eq!(changed.len(), 4);
    let mut animated = workbook(&[("temperature", PropertyValue::Float(6500.0))]);
    animated
        .properties
        .set_keyframe(
            &path("temperature"),
            Keyframe::linear(tt(0), PropertyValue::Float(6500.0)),
        )
        .unwrap();
    animated
        .properties
        .set_keyframe(
            &path("temperature"),
            Keyframe::linear(tt(10), PropertyValue::Float(8000.0)),
        )
        .unwrap();
    let g5 =
        grades(&build_effect_render_graph(std::slice::from_ref(&animated), tt(5), WS).unwrap());
    assert_eq!(g5.len(), 1);
    assert!((g5[0].temperature() - 7250.0).abs() <= 1.0);
    let g10 =
        grades(&build_effect_render_graph(std::slice::from_ref(&animated), tt(10), WS).unwrap());
    assert!(g10.len() == 1 && (g10[0].temperature() - 8000.0).abs() <= 1.0);
    assert_ne!(g5[0].matrix(), g10[0].matrix());
    // Validation unit checks.
    assert!(WhiteBalanceWorkbookGrade::new(999.0, 0.0, 100.0, white, WS).is_err());
    assert!(WhiteBalanceWorkbookGrade::new(6500.0, 151.0, 100.0, white, WS).is_err());
    assert!(WhiteBalanceWorkbookGrade::new(6500.0, 0.0, 101.0, white, WS).is_err());
    assert!(WhiteBalanceWorkbookGrade::new(6500.0, 0.0, 100.0, [-1.0, 1.0, 1.0], WS).is_err());
    assert!(WhiteBalanceWorkbookGrade::new(6500.0, 0.0, 100.0, [0.0; 3], WS).is_err());
    let fp = warm.semantic_fingerprint();
    assert_eq!(fp, warm.semantic_fingerprint());
    assert_ne!(
        fp,
        WhiteBalanceWorkbookGrade::new(8000.0, 1.0, 100.0, white, WS)
            .unwrap()
            .semantic_fingerprint()
    );
}

use super::*;
use crate::{
    apply_compiled_effect_graph_rgba_f32, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline, EffectColorDomain, EffectFloatFrameView, EffectFrameExtent,
    EffectType, EffectValueFormat, EffectWorkingPrecision, MaskShape,
};
use mondrian_core::{
    automation::{InterpolationType, Keyframe, PropertyMutation},
    mask_data::{MaskParticipation, MaskShapeInterpolation},
    ColorFrameAlpha, ImageSampling, MaskId, PropertyHost,
};

const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn rectangle_shape(x: f32) -> MaskShape {
    MaskShape::Rectangle {
        x,
        y: 0.25,
        width: 0.2,
        height: 0.5,
        corner_radius: 0.0,
    }
}

fn mask(x: f32) -> MaskComponent {
    let mut mask = MaskComponent::new(
        "path".into(),
        crate::MaskEvaluation { shape: rectangle_shape(x), ..Default::default() },
    );
    mask.participation = MaskParticipation::EffectOnly;
    mask
}

fn set(effect: &mut EffectNode, name: &str, value: PropertyValue) {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: effect.effect_type.property_path(name),
            value,
        })
        .unwrap();
}

fn stroke(path: Option<MaskId>) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::MaskPathStroke).unwrap();
    set(&mut effect, "path", PropertyValue::MaskReference(path));
    set(&mut effect, "brush_size", PropertyValue::Float(3.0));
    set(&mut effect, "spacing", PropertyValue::Float(0.0));
    effect
}

fn prepare(
    effect: &EffectNode,
    masks: &[MaskComponent],
) -> Result<PreparedEffectProgram, EffectGraphBuildError> {
    PreparedEffectProgram::prepare(std::slice::from_ref(effect), masks, SPACE)
}

fn draws(graph: &CompiledEffectGraph) -> usize {
    lower_effect_graph_to_gpu_pipeline(graph).unwrap().spatial_stage_count()
}

#[test]
fn scribble_wiggle_tracks_resolved_phase_across_seeks() {
    let selected = mask(0.125);
    let mut node = instantiate_effect_node(EffectType::Scribble).unwrap();
    set(
        &mut node,
        "path",
        PropertyValue::MaskReference(Some(selected.id)),
    );
    set(&mut node, "wiggles_per_second", PropertyValue::Float(10.));
    for mode in ["static", "jumpy", "smooth"] {
        set(&mut node, "wiggle_type", PropertyValue::Enum(mode.into()));
        let program = prepare(&node, std::slice::from_ref(&selected)).unwrap();
        let sample = |n| program.evaluate(TimelineTime::new(n, 20).unwrap()).unwrap();
        let zero = sample(0);
        let next = sample(2);
        let half = sample(1);
        assert_eq!(sample(0).identity(), zero.identity());
        assert_eq!(zero.identity() == next.identity(), mode == "static");
        assert_eq!(zero.identity() == half.identity(), mode != "smooth");
    }
}

#[test]
fn scribble_requires_complete_controls_and_canonicalizes_single_path_order() {
    let selected = mask(0.125);
    let mut current = instantiate_effect_node(EffectType::Scribble).unwrap();
    set(
        &mut current,
        "path",
        PropertyValue::MaskReference(Some(selected.id)),
    );
    let compile = |node: &EffectNode| {
        prepare(node, std::slice::from_ref(&selected))
            .unwrap()
            .evaluate(TimelineTime::ZERO)
            .unwrap()
    };
    assert_eq!(current.properties.iter().count(), 26);
    let fresh = compile(&current);
    let controls = [
        "all_masks",
        "sequential_fill",
        "path_overlap",
        "path_overlap_variation",
    ];
    for missing in 1..16 {
        let mut incomplete = current.clone();
        for (index, key) in controls.iter().enumerate() {
            if missing & (1 << index) != 0 {
                incomplete
                    .properties
                    .remove_property(&EffectType::Scribble.property_path(key))
                    .unwrap();
            }
        }
        let reopened = serde_json::from_slice(&serde_json::to_vec(&incomplete).unwrap()).unwrap();
        assert!(
            matches!(
                prepare(&reopened, std::slice::from_ref(&selected)),
                Err(EffectGraphBuildError::InvalidAuthorState { .. })
            ),
            "accepted missing controls {missing:04b}"
        );
    }
    for (name, impact) in [
        (
            "all_masks",
            mondrian_core::automation::ParameterCacheImpact::Topology,
        ),
        (
            "sequential_fill",
            mondrian_core::automation::ParameterCacheImpact::Value,
        ),
    ] {
        let property =
            current.properties.property(&EffectType::Scribble.property_path(name)).unwrap();
        assert_eq!(property.descriptor.schema.cache_impact, impact);
    }
    set(
        &mut current,
        "path_overlap_variation",
        PropertyValue::Float(0.),
    );
    let neutral = compile(&current);
    assert_ne!(fresh.identity(), neutral.identity());
    set(&mut current, "sequential_fill", PropertyValue::Bool(false));
    assert_eq!(neutral.identity(), compile(&current).identity());
    let mut reopened: EffectNode =
        serde_json::from_slice(&serde_json::to_vec(&current).unwrap()).unwrap();
    assert_eq!(neutral.identity(), compile(&reopened).identity());
    reopened
        .properties
        .remove_property(&EffectType::Scribble.property_path("end"))
        .unwrap();
    assert!(matches!(
        prepare(&reopened, &[selected]),
        Err(EffectGraphBuildError::InvalidAuthorState { .. })
    ));
}

#[test]
fn scribble_all_masks_keeps_authored_order_across_hold_animation() {
    let later = TimelineTime::new(2, 3).unwrap();
    let mut effect = instantiate_effect_node(EffectType::Scribble).unwrap();
    let path = EffectType::Scribble.property_path("all_masks");
    for (time, all) in [(TimelineTime::ZERO, false), (later, true)] {
        effect
            .properties
            .set_keyframe(
                &path,
                Keyframe::from_preset(time, PropertyValue::Bool(all), InterpolationType::Hold),
            )
            .unwrap();
    }
    let mut masks = [mask(0.0), mask(0.5)];
    let program = prepare(&effect, &masks).unwrap();
    assert_eq!(draws(&program.evaluate(TimelineTime::ZERO).unwrap()), 0);
    let active = program.evaluate(later).unwrap();
    assert_eq!(draws(&active), 1);
    masks.reverse();
    assert_ne!(
        active.identity(),
        prepare(&effect, &masks).unwrap().evaluate(later).unwrap().identity()
    );
}

#[test]
fn scribble_roundtrips_exact_mask_binding_and_seed_changes_graph_identity() {
    let key = TimelineTime::new(1, 3).unwrap();
    let mut selected = mask(0.1);
    selected.set_shape_animation_enabled(true, TimelineTime::ZERO).unwrap();
    selected
        .write_shape(key, rectangle_shape(0.5), MaskShapeInterpolation::Hold)
        .unwrap();
    let mut scribble = instantiate_effect_node(EffectType::Scribble).unwrap();
    assert_eq!(
        draws(&prepare(&scribble, &[]).unwrap().evaluate(key).unwrap()),
        0
    );
    set(
        &mut scribble,
        "path",
        PropertyValue::MaskReference(Some(selected.id)),
    );
    let program = prepare(&scribble, std::slice::from_ref(&selected)).unwrap();
    let resolved = program.evaluate(key).unwrap();
    assert_eq!(draws(&resolved), 1);
    assert_ne!(
        resolved.identity(),
        program.evaluate(TimelineTime::ZERO).unwrap().identity()
    );
    let clone: EffectNode =
        serde_json::from_slice(&serde_json::to_vec(&scribble).unwrap()).unwrap();
    assert_eq!(
        resolved.identity(),
        prepare(&clone, std::slice::from_ref(&selected))
            .unwrap()
            .evaluate(key)
            .unwrap()
            .identity()
    );
    set(&mut scribble, "seed", PropertyValue::Int(2));
    assert_ne!(
        resolved.identity(),
        prepare(&scribble, std::slice::from_ref(&selected))
            .unwrap()
            .evaluate(key)
            .unwrap()
            .identity()
    );
    assert!(prepare(&scribble, &[]).is_err());
    selected = MaskComponent::new(
        "open".into(),
        crate::MaskEvaluation {
            shape: MaskShape::Path {
                points: vec![mondrian_core::mask_data::BezierPoint::new(glam::Vec2::ZERO)],
                closed: false,
            },
            ..Default::default()
        },
    );
    set(
        &mut scribble,
        "path",
        PropertyValue::MaskReference(Some(selected.id)),
    );
    assert!(
        matches!(prepare(&scribble, &[selected]), Err(EffectGraphBuildError::InvalidAuthorState { reason, .. }) if reason.contains("closed"))
    );
}

#[test]
fn scribble_sequential_and_independent_trim_have_one_union_of_coverage() {
    let mut effect = instantiate_effect_node(EffectType::Scribble).unwrap();
    set(
        &mut effect,
        "path",
        PropertyValue::MaskReference(Some(MaskId::new())),
    );
    set(&mut effect, "all_masks", PropertyValue::Bool(true));
    for (name, value) in [
        ("angle", 0.0),
        ("curvature", 0.0),
        ("curvature_variation", 0.0),
        ("spacing_variation", 0.0),
        ("path_overlap_variation", 0.0),
        ("spacing", 9.0),
        ("end", 50.0),
        ("opacity", 0.5),
    ] {
        set(&mut effect, name, PropertyValue::Float(value));
    }
    let source = [[0.0; 4]; 1000];
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let sample = |effect: &EffectNode, masks: &[MaskComponent]| {
        let graph = prepare(effect, masks).unwrap().evaluate(TimelineTime::ZERO).unwrap();
        assert_eq!(draws(&graph), 1);
        let frame = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(100, 10),
                format,
                ImageSampling::UNIT_SQUARE,
                &source,
            ),
            &graph,
            0,
        )
        .unwrap();
        [14usize, 24, 44, 64, 74].map(|x| frame.pixels()[400 + x][3])
    };
    let mut masks = [mask(0.1), mask(0.6)];
    assert_eq!(sample(&effect, &masks), [0.5, 0.5, 0., 0., 0.]);
    masks.reverse();
    assert_eq!(sample(&effect, &masks), [0., 0., 0., 0.5, 0.5]);
    set(&mut effect, "sequential_fill", PropertyValue::Bool(false));
    assert_eq!(sample(&effect, &masks), [0.5, 0., 0., 0.5, 0.]);
    set(&mut effect, "end", PropertyValue::Float(100.0));
    assert_eq!(
        sample(&effect, &[mask(0.1), mask(0.1)]),
        [0.5, 0.5, 0., 0., 0.]
    );
}

#[test]
fn scribble_all_masks_checks_active_geometry_and_refuses_ambiguous_or_oversized_sets() {
    let mut effect = instantiate_effect_node(EffectType::Scribble).unwrap();
    set(&mut effect, "all_masks", PropertyValue::Bool(true));
    let mut open = MaskComponent::new(
        "open".into(),
        crate::MaskEvaluation {
            shape: MaskShape::Path { points: vec![], closed: false },
            ..Default::default()
        },
    );
    open.participation = MaskParticipation::EffectOnly;
    let closed = mask(0.1);
    assert!(
        matches!(prepare(&effect,&[closed.clone(),open.clone()]), Err(EffectGraphBuildError::InvalidAuthorState { reason,.. }) if reason.contains("closed"))
    );
    open.enabled = false;
    assert!(prepare(&effect, std::slice::from_ref(&open)).is_err());
    assert!(prepare(&effect, &[closed.clone(), open.clone()]).is_ok());
    open.id = closed.id;
    assert!(prepare(&effect, &[closed, open]).is_err());
    let many = (0..=crate::mask_path_stroke::MASK_PATH_STROKE_MAX_PATHS)
        .map(|_| mask(0.1))
        .collect::<Vec<_>>();
    assert!(
        matches!(prepare(&effect,&many), Err(EffectGraphBuildError::InvalidAuthorState {reason,..}) if reason.contains("resolved shapes"))
    );
}

#[test]
fn scribble_fills_both_concave_spans_and_leaves_the_gap_transparent() {
    let selected = MaskComponent::new(
        "concave stencil".into(),
        crate::MaskEvaluation {
            shape: MaskShape::Path {
                points: [
                    (0.1, 0.1),
                    (0.9, 0.1),
                    (0.9, 0.9),
                    (0.7, 0.9),
                    (0.7, 0.3),
                    (0.3, 0.3),
                    (0.3, 0.9),
                    (0.1, 0.9),
                ]
                .into_iter()
                .map(|(x, y)| mondrian_core::mask_data::BezierPoint::new(glam::Vec2::new(x, y)))
                .collect(),
                closed: true,
            },
            ..Default::default()
        },
    );
    let mut selected = selected;
    selected.participation = MaskParticipation::EffectOnly;
    let mut scribble = instantiate_effect_node(EffectType::Scribble).unwrap();
    set(
        &mut scribble,
        "path",
        PropertyValue::MaskReference(Some(selected.id)),
    );
    for control in [
        "angle",
        "curvature",
        "curvature_variation",
        "spacing_variation",
        "path_overlap_variation",
    ] {
        set(&mut scribble, control, PropertyValue::Float(0.0));
    }
    set(
        &mut scribble,
        "color",
        PropertyValue::Color(mondrian_core::Color { r: 1.7, g: -0.12, b: 0.63, a: 0.5 }),
    );
    let source = vec![[0.27, 1.2, 0.0, 0.4]; 10000];
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let render = |scribble: &EffectNode| {
        let graph = prepare(scribble, std::slice::from_ref(&selected))
            .unwrap()
            .evaluate(TimelineTime::ZERO)
            .unwrap();
        apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(100, 100),
                format,
                ImageSampling::UNIT_SQUARE,
                &source,
            ),
            &graph,
            0,
        )
        .unwrap()
    };
    let output = render(&scribble);
    for x in [20, 80] {
        assert_eq!(output.pixels()[62 * 100 + x], [1.7, -0.12, 0.63, 0.5]);
    }
    assert_eq!(output.pixels()[62 * 100 + 50], [0.0; 4]);
    assert!(
        output.pixels()[65 * 100 + 89][3] > 0.2,
        "neighboring strokes connect along the mask edge"
    );
    assert_eq!(output.pixels()[65 * 100 + 50], [0.0; 4]);
    set(&mut scribble, "end", PropertyValue::Float(0.0));
    assert!(render(&scribble).pixels().iter().all(|&pixel| pixel == [0.0; 4]));
}

#[test]
fn mask_path_stroke_resolves_an_exact_hold_key_by_id_and_ignores_unrelated_masks() {
    let key = TimelineTime::new(1, 3).unwrap();
    let before = TimelineTime::new(1, 4).unwrap();
    let mut selected = mask(0.1);
    let mut other = mask(0.7);
    selected.set_shape_animation_enabled(true, TimelineTime::ZERO).unwrap();
    selected
        .write_shape(key, rectangle_shape(0.3), MaskShapeInterpolation::Hold)
        .unwrap();
    selected
        .write_shape(
            TimelineTime::ONE,
            rectangle_shape(0.5),
            MaskShapeInterpolation::Hold,
        )
        .unwrap();
    let effect = stroke(Some(selected.id));
    let original = prepare(&effect, &[selected.clone(), other.clone()]).unwrap();
    selected.name = "renamed path".into();
    other.enabled = false;
    let reordered = prepare(&effect, &[other, selected]).unwrap();

    let at = original.evaluate(key).unwrap();
    assert_eq!(draws(&at), 1);
    assert_eq!(at.identity(), reordered.evaluate(key).unwrap().identity());
    assert_ne!(at.identity(), original.evaluate(before).unwrap().identity());
    assert_eq!(
        original.evaluate(before).unwrap().identity(),
        original.evaluate(TimelineTime::ZERO).unwrap().identity(),
    );
}

#[test]
fn mask_path_stroke_rejects_broken_references_and_all_masks_retains_only_enabled_geometry() {
    let first = mask(0.1);
    let second = mask(0.55);
    let selected = stroke(Some(first.id));
    let mut disabled = first.clone();
    disabled.enabled = false;
    for masks in [
        vec![second.clone()],
        vec![disabled.clone()],
        vec![first.clone(), disabled.clone()],
    ] {
        assert!(matches!(
            prepare(&selected, &masks),
            Err(EffectGraphBuildError::InvalidAuthorState { .. })
        ));
    }
    let mut all = stroke(Some(MaskId::new()));
    set(&mut all, "all_masks", PropertyValue::Bool(true));
    assert!(matches!(
        prepare(&all, &[disabled.clone()]),
        Err(EffectGraphBuildError::InvalidAuthorState { .. })
    ));
    assert!(matches!(
        prepare(&all, &[first, disabled.clone()]),
        Err(EffectGraphBuildError::InvalidAuthorState { .. })
    ));
    let clean = prepare(&all, std::slice::from_ref(&second))
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap();
    let with_disabled = prepare(&all, &[disabled, second])
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap();
    assert_eq!(draws(&clean), 1);
    assert_eq!(clean.identity(), with_disabled.identity());
}

#[test]
fn mask_path_stroke_can_animate_from_unbound_to_ordered_all_masks() {
    let later = TimelineTime::new(2, 3).unwrap();
    let mut effect = stroke(None);
    let path = EffectType::MaskPathStroke.property_path("all_masks");
    for (time, all) in [(TimelineTime::ZERO, false), (later, true)] {
        effect
            .properties
            .set_keyframe(
                &path,
                Keyframe::from_preset(time, PropertyValue::Bool(all), InterpolationType::Hold),
            )
            .unwrap();
    }
    let first = mask(0.1);
    let second = mask(0.55);
    let program = prepare(&effect, &[first.clone(), second.clone()]).unwrap();
    let reverse = prepare(&effect, &[second, first]).unwrap();
    assert_eq!(draws(&program.evaluate(TimelineTime::ZERO).unwrap()), 0);
    let active = program.evaluate(later).unwrap();
    assert_eq!(draws(&active), 1);
    assert_ne!(
        active.identity(),
        reverse.evaluate(later).unwrap().identity()
    );
}

#[test]
fn mask_path_stroke_empty_trim_only_preserves_source_in_overlay_mode() {
    let source = mask(0.15);
    let mut empty = stroke(Some(source.id));
    set(&mut empty, "start", PropertyValue::Float(80.0));
    set(&mut empty, "end", PropertyValue::Float(20.0));
    let compiled = prepare(&empty, std::slice::from_ref(&source))
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap();
    assert_eq!(draws(&compiled), 0);

    for style in ["on_transparent", "reveal_original"] {
        set(&mut empty, "paint_style", PropertyValue::Enum(style.into()));
        let graph = prepare(&empty, std::slice::from_ref(&source))
            .unwrap()
            .evaluate(TimelineTime::ZERO)
            .unwrap();
        assert_eq!(draws(&graph), 1);
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let input = [[1.4, -0.125, 0.35, 0.75]; 16];
        let result = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(4, 4),
                format,
                ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &graph,
            0,
        )
        .unwrap();
        assert!(result.pixels().iter().all(|p| *p == [0.0; 4]));
    }
}
#[test]
fn scribble_animated_path_overlap_seeks_in_physical_pixels() {
    let mut effect = instantiate_effect_node(EffectType::Scribble).unwrap();
    let selected = mask(0.25);
    set(
        &mut effect,
        "path",
        PropertyValue::MaskReference(Some(selected.id)),
    );
    for (key, v) in [
        ("spacing", 9.),
        ("angle", 0.),
        ("spacing_variation", 0.),
        ("curvature", 0.),
        ("curvature_variation", 0.),
        ("path_overlap_variation", 0.),
    ] {
        set(&mut effect, key, PropertyValue::Float(v));
    }
    let path = EffectType::Scribble.property_path("path_overlap");
    for (time, v) in [(TimelineTime::ZERO, -6.), (TimelineTime::ONE, 6.)] {
        effect
            .properties
            .set_keyframe(
                &path,
                Keyframe::from_preset(time, PropertyValue::Float(v), InterpolationType::Hold),
            )
            .unwrap();
    }
    let program = prepare(&effect, &[selected]).unwrap();
    let source = [[0.; 4]; 1000];
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let sample = |time| {
        let graph = program.evaluate(time).unwrap();
        assert_eq!(draws(&graph), 1);
        let output = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(100, 10),
                format,
                ImageSampling::UNIT_SQUARE,
                &source,
            ),
            &graph,
            0,
        )
        .unwrap();
        [12usize, 21, 26, 35, 43, 48, 60].map(|x| output.pixels()[400 + x][3])
    };
    let expanded = [0., 1., 1., 1., 1., 1., 0.];
    assert_eq!(sample(TimelineTime::ONE), expanded);
    assert_eq!(sample(TimelineTime::ZERO), [0., 0., 0., 1., 0., 0., 0.]);
    assert_eq!(sample(TimelineTime::ONE), expanded);
}

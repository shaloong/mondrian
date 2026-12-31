//! Public grade construction and the authoring registry must agree. In
//! particular a new field with its own Default cannot drift from the project
//! schema while the kernel's own unit tests keep using that same Default.

use mondrian_core::automation::PropertyMutation;
use mondrian_core::{PropertyHost, PropertyValue, TimelineTime, WorkingColorSpace};
use mondrian_effects::{
    build_effect_render_graph, instantiate_effect_node, CellPatternGrade, CellPatternParameters,
    ContourLightsGrade, ContourLightsParameters, EffectGraphNodeKind, EffectRenderOp, EffectType,
    FractalGrade, FractalNoiseGrade, FractalNoiseParameters, FractalParameters, GlowGrade,
    GlowParameters, MatteRefineGrade, MatteRefineParameters, PlasmaGrade, PlasmaParameters,
};

fn authored(kind: EffectType, space: WorkingColorSpace) -> EffectRenderOp {
    let mut node = instantiate_effect_node(kind.clone()).unwrap();
    if kind == EffectType::MatteRefine {
        // The neutral grade disappears during graph construction. Activate
        // one field so the remaining seventeen are observable too.
        node.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: kind.property_path("feather"),
            value: PropertyValue::Float(2.5),
        })
        .unwrap();
    }
    let graph = build_effect_render_graph(&[node], TimelineTime::ZERO, space).unwrap();
    let mut operations = graph.nodes.into_iter().filter_map(|node| match node.kind {
        EffectGraphNodeKind::UnaryEffect { op, .. }
        | EffectGraphNodeKind::DomainEffect { op, .. } => Some(op),
        _ => None,
    });
    let op = operations.next().expect("active built-in must emit a grade");
    assert!(
        operations.next().is_none(),
        "{kind:?} should be a single operation"
    );
    op
}

#[test]
fn typed_parameters_match_the_registry_across_working_spaces() {
    for space in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ] {
        let EffectRenderOp::Glow { grade } = authored(EffectType::Glow, space) else {
            panic!("expected glow")
        };
        let parameters = GlowParameters::default();
        assert_eq!(grade, GlowGrade::for_space(parameters, space).unwrap());
        assert_eq!(
            grade,
            GlowGrade::new(parameters, space.luminance_coefficients()).unwrap()
        );
    }
}

#[test]
fn generators_use_the_same_defaults_as_an_external_grade_caller() {
    let space = WorkingColorSpace::LinearRec709;
    let EffectRenderOp::CellPattern { grade } = authored(EffectType::CellPattern, space) else {
        panic!("expected cell pattern")
    };
    assert_eq!(
        grade,
        CellPatternGrade::new(CellPatternParameters::default()).unwrap()
    );
    let EffectRenderOp::Fractal { grade } = authored(EffectType::Fractal, space) else {
        panic!("expected fractal")
    };
    assert_eq!(
        grade,
        FractalGrade::new(FractalParameters::default()).unwrap()
    );
    let EffectRenderOp::FractalNoise { grade } = authored(EffectType::FractalNoise, space) else {
        panic!("expected fractal noise")
    };
    assert_eq!(
        grade,
        FractalNoiseGrade::new(FractalNoiseParameters::default()).unwrap()
    );
    let EffectRenderOp::Plasma { grade } = authored(EffectType::Plasma, space) else {
        panic!("expected plasma")
    };
    assert_eq!(
        grade,
        PlasmaGrade::new(PlasmaParameters::default()).unwrap()
    );
    let EffectRenderOp::ContourLights { grade, masks } = authored(EffectType::ContourLights, space)
    else {
        panic!("expected contour_lights")
    };
    assert!(masks.is_empty());
    assert_eq!(
        grade,
        ContourLightsGrade::new(ContourLightsParameters::default()).unwrap()
    );
}

#[test]
fn matte_edit_is_revalidated_without_mutating_the_source_grade() {
    let EffectRenderOp::MatteRefine { grade } =
        authored(EffectType::MatteRefine, WorkingColorSpace::LinearRec709)
    else {
        panic!("expected matte refine")
    };
    assert_eq!(
        grade,
        MatteRefineGrade::new(MatteRefineParameters {
            feather: 2.5,
            ..MatteRefineParameters::default()
        })
        .unwrap()
    );
    let mut edited = grade.parameters();
    edited.feather = f32::NAN;
    assert!(MatteRefineGrade::new(edited).is_err());
    assert_eq!(grade.feather(), 2.5);
}

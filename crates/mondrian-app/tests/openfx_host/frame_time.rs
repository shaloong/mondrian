//! Duration and effect-relative positions share scalar frame values.
use super::*;
use mondrian_app::openfx_host::describe_openfx_generator;
use mondrian_core::{
    ColorFrameAlpha, ExecutionCancellationToken, InterpolationType, Keyframe, ParameterUnit,
    TimeScale,
};
use mondrian_effects::{
    EffectColorDomain, EffectProjectGeometry, EffectValueFormat, EffectWorkingPrecision,
};

#[test]
#[ignore = "requires rebuilt Product/GeneratorProbe and MONDRIAN_OPENFX_GENERATOR_MODE=frame_time_parameters"]
fn product_preserves_duration_and_effect_relative_frames_through_curve_queries() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
        "frame_time_parameters"
    );
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
    let inspection = inspect_openfx_binary(product_executable(), &binary).unwrap();
    let id = "org.mondrian.fixture.ofx-generator";
    let description = describe_openfx_generator(product_executable(), &inspection, id).unwrap();
    let kind = mondrian_app::openfx_effect::register_selected_openfx_generator(
        product_executable(),
        &inspection,
        id,
    )
    .unwrap();
    let definition = mondrian_effects::effect_definition(&kind).unwrap();
    let [(marker_path, true)] = definition.timeline_marker_parameters() else {
        panic!("scalar AbsoluteTime definition must declare its ruler marker");
    };
    let effect = instantiate_effect_node(kind).unwrap();
    for (name, meaning, default) in [
        ("duration", OpenFxDoubleType::Time, 1.25),
        ("reference", OpenFxDoubleType::AbsoluteTime, 2.5),
    ] {
        let entry = description.parameters.iter().find(|parameter| parameter.name == name).unwrap();
        assert_eq!(entry.double_type, Some(meaning));
        assert_eq!(entry.default_value, OpenFxParameterValue::Double(default));
        assert_eq!(entry.spatial_defaults, None);
        assert_eq!(
            entry.show_time_marker,
            meaning == OpenFxDoubleType::AbsoluteTime
        );
        let property = effect
            .properties
            .iter()
            .map(|(_, property)| property)
            .find(|property| property.descriptor.display_name == name)
            .unwrap();
        assert_eq!(property.descriptor.schema.unit, ParameterUnit::Frames);
        assert_eq!(property.static_value(), &PropertyValue::Double(default));
    }
    let par = SampleAspectRatio::new(2, 1).unwrap();
    let geometry = EffectProjectGeometry::new(3, 2, par).unwrap();
    let sampling = cpu_contract_sampling(2.0);
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    let cancel = ExecutionCancellationToken::new();
    let mut session = OpenFxFilterSession::prepare_generator(
        product_executable(),
        &inspection,
        id,
        3,
        2,
        format,
        geometry,
        &mut checkpoint(&cancel),
    )
    .unwrap();
    let pid = session.worker_process_id();
    let owner = session.processor_owner();
    let mut check_frame =
        |rate, frame, bindings: &BTreeMap<String, OpenFxParameterBinding>, expected: [f32; 4]| {
            let timing = OpenFxRenderTiming {
                frame,
                frame_rate: rate,
                first_frame: -12.0,
                last_frame: 60.0,
            };
            let output =
                session.generate(&timing, sampling, bindings, &mut checkpoint(&cancel)).unwrap();
            assert_eq!(output.pixels().len(), 6);
            assert!(output
                .pixels()
                .iter()
                .all(|pixel| pixel.map(f32::to_bits) == expected.map(f32::to_bits)));
            assert_eq!(session.worker_process_id(), pid);
            assert_eq!(session.processor_owner(), owner);
            let feedback = session.take_feedback().expect("presented frame");
            let override_value = feedback
                .snapshot
                .parameter_presentation()
                .into_iter()
                .flatten()
                .find(|row| row.parameter_path() == Some(marker_path.as_str()))
                .and_then(|row| row.show_time_marker);
            assert_eq!(override_value, (frame == 8.0).then_some(false));
        };
    check_frame(24.0, 0.0, &BTreeMap::new(), [1.25, 2.5, 2.5, 0.75]);
    let explicit = constant_parameters([
        ("duration".to_owned(), OpenFxParameterValue::Double(2.75)),
        ("reference".to_owned(), OpenFxParameterValue::Double(-3.5)),
    ]);
    check_frame(24.0, 8.0, &explicit, [2.75, -3.5, -3.5, 0.75]);
    let property = effect
        .properties
        .iter()
        .map(|(_, property)| property)
        .find(|property| property.descriptor.display_name == "reference")
        .unwrap();
    let mut curve = property.clone();
    for (time, value) in [(TimelineTime::ZERO, -3.5), (TimelineTime::ONE, 8.5)] {
        curve
            .set_exact_keyframe(Keyframe::from_preset(
                time,
                PropertyValue::Double(value),
                InterpolationType::Linear,
            ))
            .unwrap();
    }
    for (num, den) in [(24, 1), (30_000, 1001)] {
        let rate = num as f64 / den as f64;
        let scale = TimeScale::new(num, den).unwrap();
        for (frame, position) in [(rate * 0.5, 2.5), (0.0, -3.5), (rate * 0.5, 2.5)] {
            let mut bindings = explicit.clone();
            bindings.insert(
                "reference".into(),
                OpenFxParameterBinding::curve(
                    OpenFxParameterValue::Double(position),
                    curve.clone(),
                    scale,
                ),
            );
            check_frame(
                rate,
                frame,
                &bindings,
                [2.75, position as f32, (position + 12.0 / rate) as f32, 0.75],
            );
        }
    }
    session.shutdown().unwrap();
}

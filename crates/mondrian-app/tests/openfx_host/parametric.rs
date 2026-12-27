use super::*;
use mondrian_core::automation::{
    AnimatedProperty, InterpolationType, ParameterValueWrite, ParametricPointEdit,
    PropertyDescriptor,
};
use mondrian_core::{
    ColorFrameAlpha, ExecutionCancellationToken, ImageSampling, ParametricCurves, ParametricPoint,
    PropertyHost,
};
use mondrian_effects::{
    EffectColorDomain, EffectFrameExtent, EffectProjectGeometry, EffectValueFormat,
    EffectWorkingPrecision,
};

const IDENTIFIER: &str = "net.sf.openfx.ColorLookupPlugin";
const INPUT: [[f32; 4]; 6] = [
    [-0.25, 0.25, 0.75, 1.0],
    [0.5, 1.25, 0.875, 1.0],
    [0.0, 1.0, 0.5, 1.0],
    [0.25, 0.75, -0.125, 1.0],
    [0.875, 0.5, 0.375, 1.0],
    [1.25, 0.0, 0.25, 1.0],
];

#[test]
#[ignore = "requires current Product and a published Natron Misc.ofx via MONDRIAN_OPENFX_COLORLOOKUP_BINARY"]
fn published_colorlookup_reads_authored_static_curves() {
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_COLORLOOKUP_BINARY").unwrap());
    let executable = product_executable();
    let inspection = inspect_openfx_binary(executable, &binary).expect("published Misc bundle");
    let plugin = inspection
        .plugins
        .iter()
        .find(|plugin| plugin.identifier == IDENTIFIER)
        .unwrap();
    assert_eq!(
        (
            plugin.api_version,
            plugin.version_major,
            plugin.version_minor
        ),
        (1, 1, 1)
    );

    let description = describe_openfx_filter(executable, &inspection, IDENTIFIER)
        .expect("admit the published ColorLookup descriptor");
    let (parameter, defaults) = description
        .parameters
        .iter()
        .find_map(|parameter| {
            if let OpenFxParameterValue::ParametricCurves(curves) = &parameter.default_value {
                Some((parameter, curves))
            } else {
                None
            }
        })
        .expect("ColorLookup transfer curves");
    assert!(parameter.can_animate);
    assert_eq!(defaults.domain(), [0.0, 1.0]);
    assert_eq!(defaults.channels().len(), 5);
    assert_eq!(
        parameter
            .parametric_channel_labels
            .iter()
            .map(|label| label.to_ascii_lowercase())
            .collect::<Vec<_>>(),
        ["master", "red", "green", "blue", "alpha"],
    );
    for channel in 0..defaults.channels().len() {
        for x in [-0.25, 0.0, 0.375, 1.0, 1.25] {
            assert_eq!(defaults.evaluate(channel, x), Some(x));
        }
    }
    let mut channels = defaults.channels().to_vec();
    // ColorLookup's Standard mode adds the master curve's deviation to
    // each RGB curve. Make red additionally use a distinct channel curve.
    channels[0] = vec![
        ParametricPoint { x: 0.0, y: 0.125 },
        ParametricPoint { x: 1.0, y: 0.875 },
    ];
    channels[1] = vec![
        ParametricPoint { x: 0.0, y: 0.0 },
        ParametricPoint { x: 1.0, y: 0.5 },
    ];
    let edited = ParametricCurves::new(defaults.domain(), channels).unwrap();
    let expected =
        INPUT.map(|[r, g, b, a]| [r * 0.25 + 0.125, g * 0.75 + 0.125, b * 0.75 + 0.125, a]);

    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    let extent = EffectFrameExtent::new(3, 2);
    let geometry = EffectProjectGeometry::new(3, 2, SampleAspectRatio::SQUARE).unwrap();
    let input =
        EffectFloatFrame::from_pixels(extent, format, ImageSampling::UNIT_SQUARE, INPUT.to_vec())
            .unwrap();
    let timing = OpenFxRenderTiming {
        frame: 0.0,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 12.0,
    };
    let clamps = ["clampBlack", "clampWhite"];
    let baseline =
        constant_parameters(clamps.map(|name| (name.into(), OpenFxParameterValue::Boolean(false))));
    let mut changed = baseline.clone();
    changed.extend(constant_parameters([(
        parameter.name.clone(),
        OpenFxParameterValue::ParametricCurves(edited.clone()),
    )]));
    let token = ExecutionCancellationToken::new();
    let mut session = OpenFxFilterSession::prepare(
        executable,
        &inspection,
        IDENTIFIER,
        3,
        2,
        format,
        geometry,
        &mut checkpoint(&token),
    )
    .unwrap();
    let owner = session.processor_owner();
    for (bindings, expected) in [
        (&baseline, &INPUT),
        (&changed, &expected),
        (&baseline, &INPUT),
    ] {
        let output = session.render(&timing, bindings, &input, &mut checkpoint(&token)).unwrap();
        assert_pixels(&output, &input, expected);
        assert_eq!(session.processor_owner(), owner);
    }
    let mut curve = AnimatedProperty::from_descriptor(
        PropertyDescriptor::new(
            "transfer",
            "Transfer",
            PropertyValue::ParametricCurves(defaults.clone()),
        )
        .with_animatable(true),
    );
    curve.enable_animation(TimelineTime::ZERO).unwrap();
    let change = TimelineTime::new(5, 48).unwrap();
    curve
        .write_value(
            change,
            PropertyValue::ParametricCurves(edited.clone()),
            InterpolationType::Hold,
        )
        .unwrap();
    let mut timeline = baseline.clone();
    timeline.insert(
        parameter.name.clone(),
        OpenFxParameterBinding::curve(
            OpenFxParameterValue::ParametricCurves(defaults.clone()),
            curve,
            mondrian_core::TimeScale::new(24, 1).unwrap(),
        ),
    );
    for (frame, expected) in [
        (0.0, &INPUT),
        (2.5, &expected),
        (1.0, &INPUT),
        (4.0, &expected),
    ] {
        let frame_timing = OpenFxRenderTiming { frame, ..timing };
        let output = session
            .render(&frame_timing, &timeline, &input, &mut checkpoint(&token))
            .unwrap();
        assert_pixels(&output, &input, expected);
        assert_eq!(session.processor_owner(), owner);
    }
    session.shutdown().unwrap();

    let kind = register_selected_openfx_filter(executable, &inspection, IDENTIFIER).unwrap();
    let mut effect = instantiate_effect_node(kind).unwrap();
    let curve_property = effect
        .properties
        .iter()
        .find_map(|(_, property)| {
            matches!(property.static_value(), PropertyValue::ParametricCurves(_))
                .then_some(property)
        })
        .expect("canonical author curve property");
    assert_eq!(
        curve_property.static_value(),
        &PropertyValue::ParametricCurves(defaults.clone())
    );
    let address = mondrian_core::AnimationParameterAddress {
        animation_track_id: curve_property.track_id,
        parameter_id: curve_property.descriptor.parameter_id().clone(),
    };
    for (channel, (before, after)) in defaults.channels().iter().zip(edited.channels()).enumerate()
    {
        for (&from, &to) in before.iter().zip(after).filter(|(from, to)| from != to) {
            let write = ParameterValueWrite::ParametricPoint {
                parameter: address.clone(),
                channel,
                edit: ParametricPointEdit::Move { from, to },
            };
            let mutation = effect
                .properties
                .prepare_parameter_write(&write, TimelineTime::ZERO)
                .unwrap()
                .unwrap();
            effect.apply_property_mutation(mutation).unwrap();
        }
    }
    for name in clamps {
        let label = &description.parameters.iter().find(|param| param.name == name).unwrap().label;
        let id = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == *label)
            .unwrap()
            .1
            .descriptor
            .parameter_id()
            .clone();
        effect.set_static_value_by_parameter(&id, PropertyValue::Bool(false)).unwrap();
    }
    let directory = tempfile::tempdir().unwrap();
    let library = directory.path().join("index.db");
    std::fs::write(&library, b"unused library fixture").unwrap();
    let archive = directory.path().join("lookup.mdp");
    let mut document = mondrian_project::ProjectDocument::new(
        "Lookup",
        mondrian_timeline::sequence::SequenceCollection::new(mondrian_timeline::Sequence::new(
            "Main",
        )),
        mondrian_core::ProjectColorEnvironment::default(),
        mondrian_timeline::SequenceSettings::default(),
        mondrian_core::ProjectSettings::default(),
    );
    let mut clip = mondrian_timeline::Clip::new(
        mondrian_core::AssetId::new(),
        TimelineTime::ZERO,
        TimelineTime::ONE,
    )
    .unwrap();
    clip.add_effect_node(effect);
    document.sequences.active_mut().unwrap().video_tracks[0].add_clip(clip).unwrap();
    mondrian_project::save_project_archive(&document, &library, &archive).unwrap();
    let reopened = mondrian_project::read_project_document_from_archive(&archive).unwrap();
    let effects = |doc: &mondrian_project::ProjectDocument| {
        doc.sequences.active().unwrap().video_tracks[0].clips[0]
            .effects
            .iter()
            .cloned()
            .collect::<Vec<_>>()
    };
    for doc in [&document, &reopened] {
        let effects = effects(doc);
        let property = effects[0].properties.property_by_address(&address).unwrap().1;
        assert_eq!(
            property
                .descriptor
                .ui_metadata
                .parametric_channel_labels
                .as_ref()
                .unwrap()
                .as_slice(),
            parameter.parametric_channel_labels.as_slice(),
        );
        assert_eq!(
            property.static_value(),
            &PropertyValue::ParametricCurves(edited.clone())
        );
        let source_range =
            TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(13, 24).unwrap()).unwrap();
        let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            &effects,
            &[],
            &[],
            &[],
            WorkingColorSpace::LinearRec709,
            EffectFrameContext::new(Rational::FPS_24, geometry, source_range).unwrap(),
            &LutPreparationCache::uncached(),
        )
        .unwrap();
        let graph = program.evaluate(TimelineTime::ZERO).unwrap();
        let output = apply_compiled_effect_graph_rgba_f32(input.view(), &graph, 0).unwrap();
        assert_pixels(&output, &input, &expected);
    }
}

fn assert_pixels(output: &EffectFloatFrame, input: &EffectFloatFrame, expected: &[[f32; 4]]) {
    assert_eq!(output.extent(), input.extent());
    assert_eq!(output.format(), input.format());
    assert_eq!(output.sampling(), input.sampling());
    assert_eq!(output.pixels().len(), expected.len());
    for (pixel, (actual, expected)) in output.pixels().iter().zip(expected).enumerate() {
        for (channel, (&actual, &expected)) in actual.iter().zip(expected).enumerate() {
            assert!(
                (actual - expected).abs() <= 2e-6,
                "pixel {pixel} channel {channel}: {actual} != {expected}",
            );
        }
    }
}

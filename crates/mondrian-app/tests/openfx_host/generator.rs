//! Independent source-free CPU Generator through the actual product child.
use super::*;
use mondrian_app::openfx_effect::register_selected_openfx_generator;
use mondrian_app::openfx_host::{describe_openfx_generator, OpenFxClipComponent};
use mondrian_core::{
    ColorFrameAlpha, ExecutionCancellationToken, ParametricCurves, ParametricPoint,
};
use mondrian_effects::{
    EffectColorDomain, EffectExecutionSession, EffectExecutionSessionConfig, EffectFloatFrame,
    EffectFrameExtent, EffectGraphNodeKind, EffectProcessorControl, EffectProjectGeometry,
    EffectValueFormat, EffectWorkingPrecision,
};

const IDENTIFIER: &str = "org.mondrian.fixture.ofx-generator";
fn format() -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    )
}
fn inspection() -> mondrian_app::openfx_adapter::OpenFxBinaryInspection {
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").expect("GeneratorProbe binary"),
    );
    inspect_openfx_binary(product_executable(), &binary)
        .expect("actual supervised Generator discovery")
}
fn timing(frame: f64) -> OpenFxRenderTiming {
    OpenFxRenderTiming {
        frame,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 12.0,
    }
}
fn literal(output: &EffectFloatFrame, frame: f32, gain: f32, components: OpenFxClipComponent) {
    assert_eq!(output.extent(), EffectFrameExtent::new(3, 2));
    let alpha = if components == OpenFxClipComponent::Rgb {
        ColorFrameAlpha::Opaque
    } else {
        ColorFrameAlpha::StraightFloat
    };
    assert_eq!(output.format(), format().with_alpha(alpha));
    for (index, actual) in output.pixels().iter().enumerate() {
        let x = index % 3;
        let native_y = 1 - index / 3;
        let green = (x + 1) as f32 / 16.0;
        let blue = (native_y + 1) as f32 / 8.0 + frame / 64.0;
        let expected = match components {
            OpenFxClipComponent::Rgba => [gain, green, blue, 0.75],
            OpenFxClipComponent::Rgb => [gain, green, blue, 1.0],
            OpenFxClipComponent::Alpha => [0.0, 0.0, 0.0, gain + green],
        };
        assert_eq!(
            actual.map(f32::to_bits),
            expected.map(f32::to_bits),
            "native coordinate/time/parameter literal at {index}"
        );
    }
}

#[test]
#[ignore = "requires rebuilt Product/GeneratorProbe and MONDRIAN_OPENFX_GENERATOR_MODE=parametric_defaults"]
fn descriptor_parametric_defaults_reach_catalog_native_render_and_archive() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
        "parametric_defaults"
    );
    let executable = product_executable();
    let inspection = inspection();
    let description = describe_openfx_generator(executable, &inspection, IDENTIFIER).unwrap();
    let parameter = description.parameters.iter().find(|param| param.name == "transfer").unwrap();
    let expected = ParametricCurves::new(
        [-1.0, 2.0],
        vec![
            vec![
                ParametricPoint { x: -0.5, y: -0.25 },
                ParametricPoint { x: 1.5, y: 0.75 },
            ],
            vec![],
            vec![
                ParametricPoint { x: -1.0, y: -1.0 },
                ParametricPoint { x: 2.0, y: 2.0 },
            ],
        ],
    )
    .unwrap();
    assert_eq!(
        parameter.default_value,
        OpenFxParameterValue::ParametricCurves(expected.clone())
    );

    let kind = register_selected_openfx_generator(executable, &inspection, IDENTIFIER).unwrap();
    let effect = instantiate_effect_node(kind).unwrap();
    let assert_default = |effect: &mondrian_effects::EffectNode| {
        let curve = effect
            .properties
            .iter()
            .find_map(|(_, property)| match property.static_value() {
                PropertyValue::ParametricCurves(curves) => Some(curves),
                _ => None,
            })
            .expect("catalog curve property");
        assert_eq!(curve, &expected);
    };
    assert_default(&effect);

    let par = SampleAspectRatio::new(2, 1).unwrap();
    let geometry = mondrian_effects::EffectProjectGeometry::new(3, 2, par).unwrap();
    let cancellation = ExecutionCancellationToken::new();
    let mut session = OpenFxFilterSession::prepare_generator(
        executable,
        &inspection,
        IDENTIFIER,
        3,
        2,
        format(),
        geometry,
        &mut checkpoint(&cancellation),
    )
    .unwrap();
    let output = session
        .generate(
            &timing(0.0),
            cpu_contract_sampling(2.0),
            &BTreeMap::new(),
            &mut checkpoint(&cancellation),
        )
        .unwrap();
    assert_eq!(output.extent(), EffectFrameExtent::new(3, 2));
    assert!(output.pixels().iter().all(|pixel| *pixel == [0.25, 0.0, -0.25, 0.75]));
    session.shutdown().unwrap();

    let mut sequence = mondrian_timeline::Sequence::new("Generator curve defaults");
    let mut clip = mondrian_timeline::Clip::new(
        mondrian_core::AssetId::new(),
        TimelineTime::ZERO,
        TimelineTime::ONE,
    )
    .unwrap();
    clip.add_effect_node(effect);
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let library = directory.path().join("index.db");
    std::fs::write(&library, b"unused library fixture").unwrap();
    let archive = directory.path().join("curves.mdp");
    let document = mondrian_project::ProjectDocument::new(
        "Generator curve defaults",
        mondrian_timeline::sequence::SequenceCollection::new(sequence),
        mondrian_core::ProjectColorEnvironment::default(),
        mondrian_timeline::SequenceSettings::default(),
        mondrian_core::ProjectSettings::default(),
    );
    mondrian_project::save_project_archive(&document, &library, &archive).unwrap();
    let reopened = mondrian_project::read_project_document_from_archive(&archive).unwrap();
    let clip = &reopened.sequences.active().unwrap().video_tracks[0].clips[0];
    assert_default(&clip.effects[0]);
}

#[test]
#[ignore = "requires rebuilt Product/GeneratorProbe in parametric_timeline mode"]
fn native_parametric_queries_sample_the_frozen_author_timeline() {
    use mondrian_core::automation::{InterpolationType, PropertyMutation};
    use mondrian_core::PropertyHost;

    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
        "parametric_timeline"
    );
    let executable = product_executable();
    let inspection = inspection();
    let kind = register_selected_openfx_generator(executable, &inspection, IDENTIFIER).unwrap();
    let mut effect = instantiate_effect_node(kind).unwrap();
    let context = EffectFrameContext::new(
        Rational::FPS_24,
        EffectProjectGeometry::new(3, 2, SampleAspectRatio::new(2, 1).unwrap()).unwrap(),
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
    )
    .unwrap();
    let compile = |effect: &mondrian_effects::EffectNode| {
        PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            std::slice::from_ref(effect),
            &[],
            &[],
            &[],
            WorkingColorSpace::LinearRec709,
            context,
            &LutPreparationCache::uncached(),
        )
        .unwrap()
    };
    let static_program = compile(&effect);
    let descriptor = effect
        .properties
        .iter()
        .find(|(_, property)| matches!(property.static_value(), PropertyValue::ParametricCurves(_)))
        .unwrap()
        .1
        .descriptor
        .clone();
    assert!(descriptor.schema.is_animatable);
    let PropertyValue::ParametricCurves(default) = descriptor.schema.default_value.clone() else {
        unreachable!("the Generator fixture declared the Parametric parameter");
    };
    let path = descriptor.path.clone();
    effect
        .apply_property_mutation(PropertyMutation::EnableAnimation {
            path: path.clone(),
            time: TimelineTime::ZERO,
        })
        .unwrap();
    let write_next_key = |effect: &mut mondrian_effects::EffectNode, y| {
        let mut channels = default.channels().to_vec();
        channels[0] = vec![ParametricPoint { x: 0.5, y }];
        channels[1] = vec![ParametricPoint { x: 0.5, y: 3.0 }];
        let curves = ParametricCurves::new(default.domain(), channels).unwrap();
        effect
            .apply_property_mutation(PropertyMutation::WriteValue {
                path: path.clone(),
                time: TimelineTime::new(3, 16).unwrap(), // frame 4.5 at the fixture rate
                value: PropertyValue::ParametricCurves(curves),
                interpolation: InterpolationType::Hold,
            })
            .unwrap();
    };
    write_next_key(&mut effect, 0.5);
    let animated = compile(&effect);
    write_next_key(&mut effect, 0.75);
    let revised = compile(&effect);

    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: 512 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    let mut owner = None;
    for (program, time, expected) in [
        (
            &animated,
            TimelineTime::new(1, 6).unwrap(),
            [0.25, 0.25, 0.625, 0.75],
        ),
        (
            &revised,
            TimelineTime::new(1, 6).unwrap(),
            [0.25, 0.25, 0.875, 0.75],
        ),
        (
            &animated,
            TimelineTime::new(3, 16).unwrap(),
            [0.25, 0.625, 0.625, 0.75],
        ),
        (
            &animated,
            TimelineTime::new(11, 48).unwrap(),
            [0.625, 0.625, 0.625, 0.75],
        ),
        (&animated, TimelineTime::ZERO, [0.25, 0.25, 0.25, 0.75]),
        (
            &static_program,
            TimelineTime::new(3, 16).unwrap(),
            [0.25, 0.25, 0.25, 0.75],
        ),
    ] {
        let graph = program.evaluate(time).unwrap();
        let mut control = EffectProcessorControl::uncancelled();
        let output = session
            .generate_compiled_rgba_f32(
                EffectFrameExtent::new(3, 2),
                format(),
                cpu_contract_sampling(2.0),
                &graph,
                -999,
                &mut control,
            )
            .unwrap();
        assert!(
            output.pixels().iter().all(|pixel| *pixel == expected),
            "{time:?}: {:?}",
            output.pixels()
        );
        let batch = control.take_feedback().unwrap();
        let native = batch.iter().next().unwrap().feedback.snapshot.native_owner();
        assert_eq!(*owner.get_or_insert(native), native);
    }
    session.retire_processor_resources();
    assert_eq!(session.diagnostics().processor_instances, 0);
}

#[test]
#[ignore = "requires normal Product and MONDRIAN_OPENFX_RECTANGLE_BINARY=official Rectangle.ofx.bundle binary"]
fn official_rectangle_generator_preserves_geometry_parameters_and_output_signal() {
    official_rectangle_generator(&[(
        [Rational::new(1, 1); 2],
        [[1, 1, 5, 4], [2, 2, 7, 5], [1, 1, 5, 4]],
    )]);
}

#[test]
#[ignore = "requires normal Product and MONDRIAN_OPENFX_RECTANGLE_BINARY=official Rectangle.ofx.bundle binary"]
fn official_rectangle_generator_changes_sampling_without_changing_project_or_native_owner() {
    // Independent raster boxes for the explicit canonical corners below. Half
    // scale is first to exercise native Create as well as later scale changes.
    official_rectangle_generator(&[
        (
            [Rational::new(1, 2); 2],
            [[0, 0, 2, 2], [1, 1, 3, 2], [0, 0, 2, 2]],
        ),
        (
            [Rational::new(3, 4), Rational::new(1, 2)],
            [[0, 0, 3, 2], [1, 1, 5, 2], [0, 0, 3, 2]],
        ),
        (
            [Rational::new(1, 1); 2],
            [[1, 1, 5, 4], [2, 2, 7, 5], [1, 1, 5, 4]],
        ),
        (
            [Rational::new(1, 2); 2],
            [[0, 0, 2, 2], [1, 1, 3, 2], [0, 0, 2, 2]],
        ),
    ]);
}

fn official_rectangle_generator(grids: &[([Rational; 2], [[u32; 4]; 3])]) {
    use mondrian_effects::{
        instantiate_effect_node_with_project_geometry, EffectProcessorExecutionOrigin,
        EffectProjectGeometry,
    };

    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_RECTANGLE_BINARY").expect("official Rectangle reference"),
    );
    let inspection = inspect_openfx_binary(product_executable(), &binary).expect("real discovery");
    let identifier = "uk.co.thefoundry.GeneratorExample";
    let description = describe_openfx_generator(product_executable(), &inspection, identifier)
        .expect("independently selected Output-only context");
    let kind = register_selected_openfx_generator(product_executable(), &inspection, identifier)
        .expect("native Generator registration");
    let (width, height) = (8, 6);
    let par = SampleAspectRatio::new(2, 1).unwrap();
    let geometry = EffectProjectGeometry::new(width, height, par).unwrap();
    let mut effect = instantiate_effect_node_with_project_geometry(kind, geometry)
        .expect("canonical project-relative parameter initialization");
    let context = EffectFrameContext::new(
        Rational::FPS_24,
        geometry,
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(13, 24).unwrap()).unwrap(),
    )
    .unwrap();
    // Explicit canonical corners and colours, independent of project or SDK
    // defaults. At PAR2, canonical X coordinates are twice raster X coordinates.
    let cases = [
        ([2.0, 1.0], [10.0, 4.0], [0.25, 0.5, 0.75, 1.0]),
        ([4.0, 2.0], [14.0, 5.0], [0.5, 0.25, 0.125, 0.5]),
        ([2.0, 1.0], [10.0, 4.0], [0.25, 0.5, 0.75, 0.0]),
    ];
    let mut programs = Vec::new();
    for (corner1, corner2, colour) in cases {
        for (name, value) in [
            ("corner1", PropertyValue::DoubleVec2(corner1)),
            ("corner2", PropertyValue::DoubleVec2(corner2)),
            ("colour", PropertyValue::DoubleColor(colour)),
        ] {
            // Resolve the actual descriptor label rather than duplicating the
            // adapter's private native-name-to-ParameterId encoding.
            let native = description.parameters.iter().find(|p| p.name == name).unwrap();
            let id = {
                let mut matches = effect
                    .properties
                    .iter()
                    .filter(|(_, p)| p.descriptor.display_name == native.label);
                let id =
                    matches.next().expect("authored parameter").1.descriptor.parameter_id().clone();
                assert!(
                    matches.next().is_none(),
                    "reference labels must be unambiguous"
                );
                id
            };
            effect
                .set_static_value_by_parameter(&id, value)
                .expect("canonical parameter edit");
        }
        programs.push(
            PreparedEffectProgram::prepare_hierarchical_with_frame_context(
                &[effect.clone()],
                &[],
                &[],
                &[],
                WorkingColorSpace::LinearRec709,
                context,
                &LutPreparationCache::uncached(),
            )
            .expect("source-free native program"),
        );
    }
    let author = serde_json::to_value(&effect).unwrap();
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: 512 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    let mut identity = None;
    let mut invocation = 0;
    #[cfg(target_os = "linux")]
    let mut process_start = None;
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for (scale, boxes) in grids {
            let sampling = mondrian_core::ImageSampling::new(par, *scale).unwrap();
            for (frame, case) in [(0, 0), (6, 1), (3, 0), (9, 2), (6, 1)] {
                let graph = programs[case].evaluate(TimelineTime::new(frame, 24).unwrap()).unwrap();
                assert!(graph.node_profiles().keys().all(|id| !matches!(
                    graph.graph().node(*id).unwrap().kind,
                    EffectGraphNodeKind::Source
                )));
                let mut control = EffectProcessorControl::uncancelled();
                let output = session
                    .generate_compiled_rgba_f32(
                        EffectFrameExtent::new(width, height),
                        format(),
                        sampling,
                        &graph,
                        -999,
                        &mut control,
                    )
                    .expect("actual Output-only native Render");
                assert_eq!(output.extent(), EffectFrameExtent::new(width, height));
                assert_eq!(output.format().alpha(), ColorFrameAlpha::PremultipliedFloat);
                assert_eq!(output.sampling(), sampling);
                let (_, _, colour) = cases[case];
                let [x1, y1, x2, y2] = boxes[case];
                for (index, actual) in output.pixels().iter().enumerate() {
                    let x = index as u32 % width;
                    let y = height - 1 - index as u32 / width;
                    // This SDK example declares PM output and emits literal RGBA
                    // parameter values without further scaling. Preserve that
                    // producer signal, including nonzero RGB at zero alpha; do not
                    // infer its colour-picker semantics from a host pixel result.
                    let expected = if x >= x1 && x < x2 && y >= y1 && y < y2 {
                        colour.map(|v| v as f32)
                    } else {
                        [0.0; 4]
                    };
                    assert_eq!(
                        actual.map(f32::to_bits),
                        expected.map(f32::to_bits),
                        "frame{frame} pixel{index}"
                    );
                }
                let batch = control.take_feedback().expect("actual native invocation");
                assert_eq!(batch.len(), 1);
                let receipt = batch.iter().next().unwrap();
                assert_eq!(
                    receipt.preparation.input_role,
                    mondrian_effects::EffectFloatProcessorInputRole::NoImage
                );
                let observed = (
                    receipt.feedback.owner,
                    receipt.feedback.origin,
                    receipt.feedback.snapshot.native_owner(),
                );
                if let Some(expected) = identity {
                    assert_eq!(
                        observed, expected,
                        "parameter/Seek changes retain one native owner"
                    );
                } else {
                    identity = Some(observed);
                    let EffectProcessorExecutionOrigin::SupervisedChild { process_id } =
                        receipt.feedback.origin
                    else {
                        panic!("real reference must execute in Product child");
                    };
                    #[cfg(target_os = "linux")]
                    {
                        let pid = process_id.get();
                        assert_selected_product_worker_image(pid);
                        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
                        let start = stat
                            .rsplit_once(')')
                            .unwrap()
                            .1
                            .split_whitespace()
                            .nth(19)
                            .unwrap()
                            .to_owned();
                        process_start = Some((pid, start));
                    }
                    #[cfg(not(target_os = "linux"))]
                    let _ = process_id;
                }
                assert!(receipt.feedback.snapshot.invocation() > invocation);
                invocation = receipt.feedback.snapshot.invocation();
                assert_eq!(session.diagnostics().processor_instances, 1);
                assert_eq!(session.diagnostics().cache_entries, 0);
            }
        }
    }));
    session.retire_processor_resources();
    assert_eq!(session.diagnostics().processor_instances, 0);
    drop(session);
    if let Err(panic) = target {
        std::panic::resume_unwind(panic);
    }
    assert_eq!(serde_json::to_value(&effect).unwrap(), author);
    #[cfg(target_os = "linux")]
    if let Some((pid, start)) = process_start {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(error) if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {}
            Ok(stat) => assert_ne!(
                stat.rsplit_once(')').unwrap().1.split_whitespace().nth(19).unwrap(),
                start,
                "original native child must be reaped"
            ),
            Err(error) => panic!("native retirement observation failed: {error}"),
        }
    }
}

#[test]
#[ignore = "requires rebuilt normal product and MONDRIAN_OPENFX_GENERATOR_BINARY=GeneratorProbe; no fault mode"]
fn output_only_generator_direct_and_prepared_graph_preserve_time_extent_and_owner() {
    assert!(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_MODE").is_none());
    generator_direct_and_prepared_graph_preserve_time_extent_and_owner(OpenFxClipComponent::Rgba);
}

#[test]
#[ignore = "requires normal Product and GeneratorProbe packed_rgb or packed_alpha mode"]
fn packed_generator_uses_host_selected_output_in_direct_and_graph_paths() {
    let mode = std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap();
    let components = match mode.as_str() {
        "packed_rgb" => OpenFxClipComponent::Rgb,
        "packed_alpha" => OpenFxClipComponent::Alpha,
        _ => panic!("packed Generator mode required"),
    };
    generator_direct_and_prepared_graph_preserve_time_extent_and_owner(components);
}

#[test]
#[ignore = "requires rebuilt product and GeneratorProbe with MONDRIAN_OPENFX_GENERATOR_MODE=optional_inputs"]
fn optional_inputs_generator_direct_and_prepared_graph_keep_inputs_disconnected() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").expect("mode"),
        "optional_inputs"
    );
    generator_direct_and_prepared_graph_preserve_time_extent_and_owner(OpenFxClipComponent::Rgba);
}

fn generator_direct_and_prepared_graph_preserve_time_extent_and_owner(
    components: OpenFxClipComponent,
) {
    let inspection = inspection();
    let description = describe_openfx_generator(product_executable(), &inspection, IDENTIFIER)
        .expect("Generator descriptor");
    assert_eq!(description.parameters.len(), 1);
    assert_eq!(
        description
            .clips
            .iter()
            .find(|clip| clip.name == "Output")
            .unwrap()
            .supported_components,
        [components],
    );
    assert_eq!(description.parameters[0].name, "gain");
    assert_eq!(
        description.parameters[0].default_value,
        OpenFxParameterValue::Double(0.5)
    );
    // A Generator-only class cannot be admitted by the unchanged Filter API.
    assert!(describe_openfx_filter(product_executable(), &inspection, IDENTIFIER).is_err());
    let token = ExecutionCancellationToken::new();
    let mut direct = OpenFxFilterSession::prepare_generator(
        product_executable(),
        &inspection,
        IDENTIFIER,
        3,
        2,
        format(),
        mondrian_effects::EffectProjectGeometry::new(
            3,
            2,
            mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
        )
        .expect("explicit owner project geometry"),
        &mut checkpoint(&token),
    )
    .expect("one Generator owner");
    let pid = direct.worker_process_id();
    let owner = direct.processor_owner();
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for (frame, gain) in [(0.0, 0.25), (6.0, 0.5), (3.0, 0.25), (6.0, 0.5)] {
            let parameters =
                constant_parameters([("gain".to_owned(), OpenFxParameterValue::Double(gain))]);
            let output = direct
                .generate(
                    &timing(frame),
                    cpu_contract_sampling(2.0),
                    &parameters,
                    &mut checkpoint(&token),
                )
                .expect("actual no-input Generator Render");
            literal(&output, frame as f32, gain as f32, components);
            if components != OpenFxClipComponent::Rgba {
                let layout = direct
                    .query_image_layout(
                        &timing(frame),
                        &parameters,
                        None,
                        cpu_contract_sampling(2.0),
                        &mut checkpoint(&token),
                    )
                    .expect("selected packed Generator layout");
                let image = direct
                    .produce_image(
                        &timing(frame),
                        &parameters,
                        None,
                        cpu_contract_sampling(2.0),
                        &mut checkpoint(&token),
                    )
                    .expect("complete packed Generator output");
                assert_eq!(image.layout(), layout);
                assert_eq!(image.pixel_bounds(), [0, 0, 3, 2]);
                assert_eq!(image.domain().canonical_region(), [0.0, 0.0, 6.0, 2.0]);
                literal(
                    image.image().unwrap().0,
                    frame as f32,
                    gain as f32,
                    components,
                );
            }
            assert_eq!(direct.worker_process_id(), pid);
            assert_eq!(direct.processor_owner(), owner);
        }
        let mut invalid = timing(0.0);
        invalid.frame = 13.0;
        assert!(matches!(
            direct.generate(
                &invalid,
                cpu_contract_sampling(2.0),
                &BTreeMap::new(),
                &mut checkpoint(&token)
            ),
            Err(OpenFxHostError::Invalid(_))
        ));
        assert_eq!(
            direct.worker_process_id(),
            pid,
            "invalid metadata does not replace original owner"
        );
    }));
    let shutdown = direct.shutdown();
    drop(direct);
    if let Err(panic) = target {
        std::panic::resume_unwind(panic);
    }
    shutdown.expect("original bounded Generator shutdown");

    let kind = register_selected_openfx_generator(product_executable(), &inspection, IDENTIFIER)
        .expect("Generator graph definition");
    let mut effect = instantiate_effect_node(kind).expect("source occurrence");
    let gain_id = effect
        .properties
        .iter()
        .find(|(_, p)| p.descriptor.display_name == "Gain")
        .expect("gain")
        .1
        .descriptor
        .parameter_id()
        .clone();
    effect
        .set_static_value_by_parameter(&gain_id, PropertyValue::Double(0.25))
        .expect("canonical gain");
    let frame_context = EffectFrameContext::new(
        Rational::FPS_24,
        mondrian_effects::EffectProjectGeometry::new(3, 2, SampleAspectRatio::new(2, 1).unwrap())
            .expect("explicit owner project geometry"),
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(13, 24).unwrap()).unwrap(),
    )
    .unwrap();
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[effect.clone()],
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        frame_context,
        &LutPreparationCache::uncached(),
    )
    .expect("real source-free PreparedEffectProgram");
    effect
        .set_static_value_by_parameter(&gain_id, PropertyValue::Double(0.5))
        .expect("canonical changed gain");
    let changed = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[effect],
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        frame_context,
        &LutPreparationCache::uncached(),
    )
    .expect("same occurrence with changed canonical parameters");
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: 512 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut actual_native_identity = None;
        let mut invocation = 0;
        for (frame, gain, program) in [
            (0, 0.25, &program),
            (6, 0.5, &changed),
            (3, 0.25, &program),
            (6, 0.5, &changed),
        ] {
            let graph = program
                .evaluate(TimelineTime::new(frame, 24).unwrap())
                .expect("exact current frame");
            // Public profiles cover exactly the compiled reachable nodes; the
            // executor's private schedule stays inside mondrian-effects.
            assert!(graph.node_profiles().keys().all(|id| !matches!(
                graph.graph().node(*id).unwrap().kind,
                EffectGraphNodeKind::Source
            )));
            assert!(graph.node_profiles().keys().any(|id| matches!(
                graph.graph().node(*id).unwrap().kind,
                EffectGraphNodeKind::CustomSource { .. }
            )));
            let mut control = EffectProcessorControl::uncancelled();
            let output = session
                .generate_compiled_rgba_f32(
                    EffectFrameExtent::new(3, 2),
                    format(),
                    cpu_contract_sampling(2.0),
                    &graph,
                    -999,
                    &mut control,
                )
                .expect("same-bank zero-input graph");
            literal(&output, frame as f32, gain, components);
            let batch = control.take_feedback().expect("actual source feedback");
            assert_eq!(batch.len(), 1);
            let receipt = batch.iter().next().unwrap();
            assert_eq!(
                receipt.preparation.input_role,
                mondrian_effects::EffectFloatProcessorInputRole::NoImage
            );
            let identity = (
                receipt.feedback.owner,
                receipt.feedback.origin,
                receipt.feedback.snapshot.native_owner(),
            );
            assert!(matches!(
                receipt.feedback.origin,
                mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild { .. }
            ));
            assert_ne!(
                receipt.feedback.owner, owner,
                "direct and Graph have separate original owners"
            );
            if let Some(expected) = actual_native_identity {
                assert_eq!(identity, expected);
            } else {
                actual_native_identity = Some(identity);
            }
            assert!(receipt.feedback.snapshot.invocation() > invocation);
            invocation = receipt.feedback.snapshot.invocation();
            assert_eq!(session.diagnostics().processor_instances, 1);
            assert_eq!(session.diagnostics().cache_entries, 0);
        }
    }));
    session.retire_processor_resources();
    assert_eq!(session.diagnostics().processor_instances, 0);
    drop(session);
    if let Err(panic) = target {
        std::panic::resume_unwind(panic);
    }
}

#[test]
#[ignore = "requires rebuilt product and GeneratorProbe with MONDRIAN_OPENFX_GENERATOR_MODE=required_source or required_aux; run each separately"]
fn generator_with_required_input_is_rejected_before_processing() {
    let mode = std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").expect("mode");
    assert!(matches!(mode.as_str(), "required_source" | "required_aux"));
    let actions = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_GENERATOR_ACTION_LOG").expect("fresh action log"),
    );
    assert!(!actions.exists(), "action log must start absent");
    let inspection = inspection();
    let description = describe_openfx_generator(product_executable(), &inspection, IDENTIFIER);
    let token = ExecutionCancellationToken::new();
    let mut session = OpenFxFilterSession::prepare_generator(
        product_executable(),
        &inspection,
        IDENTIFIER,
        3,
        2,
        format(),
        mondrian_effects::EffectProjectGeometry::new(3, 2, SampleAspectRatio::new(2, 1).unwrap())
            .expect("explicit owner project geometry"),
        &mut checkpoint(&token),
    )
    .expect("transport owner; native instance admission is lazy");
    let result = session.generate(
        &timing(0.0),
        cpu_contract_sampling(2.0),
        &BTreeMap::new(),
        &mut checkpoint(&token),
    );
    let shutdown = session.shutdown();
    drop(session);
    assert!(
        matches!(&description, Err(OpenFxHostError::WorkerFailed(detail)) if detail == "native status 7: "),
        "required input must fail Describe: {description:?}"
    );
    assert!(
        matches!(&result, Err(OpenFxHostError::WorkerFailed(detail)) if detail == "native status 7"),
        "required input must fail the first native request: {result:?}"
    );
    shutdown.expect("original bounded refused-owner shutdown");
    let actions = std::fs::read_to_string(actions).expect("actual plugin actions");
    for expected in [
        "OfxActionLoad",
        "OfxImageEffectActionDescribeInContext",
        "OfxActionUnload",
    ] {
        assert!(
            actions.lines().filter(|line| *line == expected).count() >= 2,
            "Describe and native request must both reach {expected}: {actions}"
        );
    }
    assert!(
        !actions.lines().any(|line| matches!(
            line,
            "OfxActionCreateInstance" | "OfxImageEffectActionRender"
        )),
        "required input must be refused before instance creation or rendering: {actions}"
    );
}

#[test]
#[ignore = "requires rebuilt product and GeneratorProbe with MONDRIAN_OPENFX_GENERATOR_MODE=no_output_fetch"]
fn output_only_generator_cannot_publish_success_without_current_output_fetch() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").expect("mode"),
        "no_output_fetch"
    );
    let inspection = inspection();
    let token = ExecutionCancellationToken::new();
    let mut session = OpenFxFilterSession::prepare_generator(
        product_executable(),
        &inspection,
        IDENTIFIER,
        3,
        2,
        format(),
        mondrian_effects::EffectProjectGeometry::new(
            3,
            2,
            mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
        )
        .expect("explicit owner project geometry"),
        &mut checkpoint(&token),
    )
    .expect("Generator owner");
    let result = session.generate(
        &timing(3.0),
        cpu_contract_sampling(2.0),
        &BTreeMap::new(),
        &mut checkpoint(&token),
    );
    let shutdown = session.shutdown();
    drop(session);
    assert!(
        matches!(result, Err(OpenFxHostError::WorkerFailed(_))),
        "unfetched Output is never a published frame: {result:?}"
    );
    shutdown.expect("original faulted owner cleanup");
}

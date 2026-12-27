use super::*;
use mondrian_core::automation::{InterpolationType, ParameterValueWrite, PropertyHost};
use mondrian_core::ColorFrameAlpha;
use mondrian_effects::{
    instantiate_effect_node_with_project_geometry, EffectColorDomain, EffectExecutionSession,
    EffectExecutionSessionConfig, EffectFrameExtent, EffectGraphNodeKind, EffectProcessorControl,
    EffectValueFormat, EffectWorkingPrecision,
};

fn size_id(effect: &mondrian_effects::EffectNode) -> mondrian_core::ParameterId {
    effect
        .properties
        .iter()
        .find(|(_, p)| p.descriptor.display_name == "size")
        .unwrap()
        .1
        .descriptor
        .parameter_id()
        .clone()
}
fn frame_context(geometry: mondrian_effects::EffectProjectGeometry) -> EffectFrameContext {
    EffectFrameContext::new(
        Rational::FPS_24,
        geometry,
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(13, 24).unwrap()).unwrap(),
    )
    .unwrap()
}
fn program(
    effect: &mondrian_effects::EffectNode,
    geometry: mondrian_effects::EffectProjectGeometry,
) -> Result<PreparedEffectProgram, mondrian_effects::EffectGraphBuildError> {
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        std::slice::from_ref(effect),
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        frame_context(geometry),
        &LutPreparationCache::uncached(),
    )
}

#[test]
#[ignore = "requires normal Product and MONDRIAN_OPENFX_RECTANGLE_BINARY=official Rectangle.ofx.bundle binary"]
fn official_rectangle_defaults_use_project_geometry_in_direct_and_authored_graph_execution() {
    use mondrian_app::openfx_effect::register_selected_openfx_generator;
    use mondrian_app::openfx_host::{describe_openfx_generator, OpenFxSpatialDefaults};
    use mondrian_core::ImageSampling;
    use mondrian_effects::EffectProjectGeometry;

    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_RECTANGLE_BINARY").expect("official Rectangle reference"),
    );
    let inspection = inspect_openfx_binary(product_executable(), &binary).unwrap();
    let identifier = "uk.co.thefoundry.GeneratorExample";
    let description =
        describe_openfx_generator(product_executable(), &inspection, identifier).unwrap();
    let kind =
        register_selected_openfx_generator(product_executable(), &inspection, identifier).unwrap();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    let extent = EffectFrameExtent::new(20, 10);
    for geometry in [
        EffectProjectGeometry::new(40, 20, SampleAspectRatio::new(2, 1).unwrap()).unwrap(),
        EffectProjectGeometry::new(30, 16, SampleAspectRatio::new(3, 2).unwrap()).unwrap(),
    ] {
        let effect = instantiate_effect_node_with_project_geometry(kind.clone(), geometry).unwrap();
        let canonical = geometry.canonical_size();
        // This test deliberately qualifies the pinned SDK's .4/.6 defaults.
        // Project dimensions, PAR, output raster and density are explicit inputs;
        // no application default or observed output supplies the expected values.
        for (name, seed) in [("corner1", 0.4), ("corner2", 0.6)] {
            let native = description.parameters.iter().find(|p| p.name == name).unwrap();
            assert_eq!(
                native.default_value,
                OpenFxParameterValue::Double2([seed; 2])
            );
            assert_eq!(
                native.spatial_defaults,
                Some(OpenFxSpatialDefaults::Normalised)
            );
            let mut properties = effect
                .properties
                .iter()
                .filter(|(_, p)| p.descriptor.display_name == native.label);
            let id = properties.next().unwrap().1.descriptor.parameter_id();
            assert!(properties.next().is_none());
            assert_eq!(
                effect.evaluate_parameter(id, TimelineTime::ZERO),
                Some(PropertyValue::DoubleVec2(canonical.map(|v| v * seed)))
            );
        }
        let author = serde_json::to_value(&effect).unwrap();
        let prepared = program(&effect, geometry).unwrap();
        let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: 512 * 1024 * 1024,
            ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
        });
        let mut direct = OpenFxFilterSession::prepare_generator(
            product_executable(),
            &inspection,
            identifier,
            extent.width(),
            extent.height(),
            format,
            geometry,
            &mut || Ok(()),
        )
        .unwrap();
        let worker = direct.worker_process_id();
        #[cfg(target_os = "linux")]
        assert_selected_product_worker_image(worker);
        let mut direct_owner = None;
        let mut graph_owner = None;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for (frame, scale) in [
                (0, [Rational::new(1, 2); 2]),
                (6, [Rational::new(1, 1); 2]),
                (3, [Rational::new(3, 4), Rational::new(1, 2)]),
            ] {
                let sampling =
                    ImageSampling::new(SampleAspectRatio::new(2, 1).unwrap(), scale).unwrap();
                let graph = prepared.evaluate(TimelineTime::new(frame, 24).unwrap()).unwrap();
                assert!(graph.node_profiles().keys().all(|id| !matches!(
                    graph.graph().node(*id).unwrap().kind,
                    EffectGraphNodeKind::Source
                )));
                let check_pixels = |output: &mondrian_effects::EffectFloatFrame| {
                    assert_eq!(output.extent(), extent);
                    assert_eq!(output.sampling(), sampling);
                    assert_eq!(output.format().alpha(), ColorFrameAlpha::PremultipliedFloat);
                    let [sx, sy] = scale.map(|r| r.to_f64());
                    let par = sampling.sample_aspect_ratio().to_f64();
                    let [x1, x2] = [0.4, 0.6].map(|v| (v * canonical[0] * sx / par) as i32);
                    let [y1, y2] = [0.4, 0.6].map(|v| (v * canonical[1] * sy) as i32);
                    for (i, pixel) in output.pixels().iter().enumerate() {
                        let x = i as i32 % extent.width() as i32;
                        let y = extent.height() as i32 - 1 - i as i32 / extent.width() as i32;
                        let alpha = if x >= x1 && x < x2 && y >= y1 && y < y2 {
                            1.0_f32
                        } else {
                            0.0
                        };
                        assert_eq!(
                            pixel.map(f32::to_bits),
                            [0.0_f32, 0.0, 0.0, alpha].map(f32::to_bits)
                        );
                    }
                };
                let timing = OpenFxRenderTiming {
                    frame: frame as f64,
                    frame_rate: 24.0,
                    first_frame: 0.0,
                    last_frame: 12.0,
                };
                // Empty bindings leave the native constructor's original defaults
                // untouched, independently of canonical author initialization.
                check_pixels(
                    &direct.generate(&timing, sampling, &BTreeMap::new(), &mut || Ok(())).unwrap(),
                );
                let receipt = direct.take_feedback().unwrap();
                let observed = (receipt.owner, receipt.snapshot.native_owner());
                if let Some(expected) = direct_owner {
                    assert_eq!(observed, expected);
                }
                direct_owner = Some(observed);
                assert_eq!(direct.worker_process_id(), worker);
                let mut control = EffectProcessorControl::uncancelled();
                check_pixels(
                    &bank
                        .generate_compiled_rgba_f32(
                            extent,
                            format,
                            sampling,
                            &graph,
                            0,
                            &mut control,
                        )
                        .unwrap(),
                );
                let feedback = control.take_feedback().unwrap();
                assert_eq!(feedback.len(), 1);
                let receipt = feedback.iter().next().unwrap();
                let observed = (
                    receipt.feedback.owner,
                    receipt.feedback.origin,
                    receipt.feedback.snapshot.native_owner(),
                );
                if let Some(expected) = graph_owner {
                    assert_eq!(observed, expected);
                }
                graph_owner = Some(observed);
                assert_eq!(bank.diagnostics().processor_instances, 1);
                assert_eq!(bank.diagnostics().cache_entries, 0);
            }
        }));
        let cleanup = direct.shutdown();
        bank.retire_processor_resources();
        assert_eq!(bank.diagnostics().processor_instances, 0);
        drop(bank);
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
        cleanup.expect("original native defaults owner must settle");
        assert_eq!(serde_json::to_value(&effect).unwrap(), author);
    }
}

#[test]
#[ignore = "requires rebuilt parent, native-v12 Product, GeneratorProbe spatial_defaults and a fresh action log"]
fn contextual_generator_graph_preserves_owner_defaults_animation_reset_and_schema_admission() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
        "spatial_defaults"
    );
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
    let inspection = inspect_openfx_binary(product_executable(), &binary).unwrap();
    let kind = mondrian_app::openfx_effect::register_selected_openfx_generator(
        product_executable(),
        &inspection,
        "org.mondrian.fixture.ofx-generator",
    )
    .unwrap();
    assert!(instantiate_effect_node(kind.clone()).is_err());
    assert!(
        instantiate_effect_node_with_project_geometry(
            kind.clone(),
            mondrian_effects::EffectProjectGeometry::new(1, 1, SampleAspectRatio::SQUARE).unwrap()
        )
        .is_err(),
        "resolve before author schema bounds, without publishing a partial node"
    );
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    for (width, height) in [(3, 2), (5, 4)] {
        let geometry = mondrian_effects::EffectProjectGeometry::new(
            width,
            height,
            SampleAspectRatio::new(2, 1).unwrap(),
        )
        .unwrap();
        let canonical = geometry.canonical_size();
        let mut effect =
            instantiate_effect_node_with_project_geometry(kind.clone(), geometry).unwrap();
        let id = size_id(&effect);
        assert_eq!(
            effect.evaluate_parameter(&id, TimelineTime::ZERO),
            Some(PropertyValue::DoubleVec2(canonical))
        );
        let defaults = program(&effect, geometry).unwrap();
        let binding = effect.params.clone();
        let address = effect.properties.unique_address_for_parameter_id(&id).unwrap();
        let (path, p) = effect.properties.property_by_address(&address).unwrap();
        let path = path.to_owned();
        let mut property = p.clone();
        property.set_animation_enabled(true);
        property
            .write_channels(
                TimelineTime::ZERO,
                &[(0, 1.0), (1, 1.0)],
                InterpolationType::Linear,
            )
            .unwrap();
        property
            .write_channels(
                TimelineTime::new(1, 4).unwrap(),
                &[(0, 2.0), (1, 3.0)],
                InterpolationType::Linear,
            )
            .unwrap();
        effect.properties.upsert(property);
        let animated = program(&effect, geometry).unwrap();
        let reset = effect
            .properties
            .prepare_parameter_write(
                &ParameterValueWrite::ResetToDefault { parameter: address },
                TimelineTime::ZERO,
            )
            .unwrap()
            .unwrap();
        effect.apply_property_mutation(reset).unwrap();
        assert_eq!(effect.params, binding);
        assert_eq!(
            effect.properties.property(&path).unwrap().static_value(),
            &PropertyValue::DoubleVec2(canonical)
        );
        assert!(!effect.properties.property(&path).unwrap().is_animated());
        let reset = program(&effect, geometry).unwrap();
        let reopened: mondrian_effects::EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap();
        assert_eq!(effect, reopened);
        let reopened = program(&reopened, geometry).unwrap();
        let wrong = mondrian_effects::EffectProjectGeometry::new(
            width + 1,
            height,
            SampleAspectRatio::new(2, 1).unwrap(),
        )
        .unwrap();
        assert!(
            program(&effect, wrong).is_err(),
            "a new canvas must not reinterpret persisted defaults"
        );
        let fresh = instantiate_effect_node_with_project_geometry(kind.clone(), geometry).unwrap();
        assert_eq!(
            fresh.evaluate_parameter(&id, TimelineTime::ZERO),
            Some(PropertyValue::DoubleVec2(canonical)),
            "registry was not edited by an instance"
        );
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: 512 * 1024 * 1024,
            ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
        });
        let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut owner = None;
            let mut invocation = 0;
            for (frame, size, program) in [
                (0, canonical, &defaults),
                (0, [1.0, 1.0], &animated),
                (6, [2.0, 3.0], &animated),
                (3, [1.5, 2.0], &animated),
                (6, canonical, &reset),
                (3, canonical, &reopened),
            ] {
                let graph = program.evaluate(TimelineTime::new(frame, 24).unwrap()).unwrap();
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
                        format,
                        cpu_contract_sampling(2.0),
                        &graph,
                        0,
                        &mut control,
                    )
                    .unwrap();
                let expected = [
                    size[0] as f32,
                    size[1] as f32,
                    (canonical[0] * 0.5 + canonical[1] * 0.25 / 16.0 + 4.0 / 128.0 + 5.0 / 1024.0)
                        as f32,
                    0.75,
                ];
                assert_eq!(output.format(), format);
                assert_eq!(output.pixels().len(), 6);
                for pixel in output.pixels() {
                    assert_eq!(pixel.map(f32::to_bits), expected.map(f32::to_bits));
                }
                let feedback = control.take_feedback().unwrap();
                assert_eq!(feedback.len(), 1);
                let receipt = feedback.iter().next().unwrap();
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
                if let Some(previous) = owner {
                    assert_eq!(identity, previous);
                } else {
                    owner = Some(identity);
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
}

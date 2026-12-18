//! Real Filter pixels and identity at different raster densities.
use super::*;
use mondrian_core::{ColorFrameAlpha, ImageSampling};
use mondrian_effects::{
    EffectColorDomain, EffectFloatFrame, EffectFrameExtent, EffectProjectGeometry,
    EffectValueFormat, EffectWorkingPrecision,
};

#[test]
#[ignore = "requires normal Product and MONDRIAN_OPENFX_REFERENCE_BINARY=official Basic.ofx.bundle binary"]
fn output_domain_query_admits_actual_input_before_native_work() {
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").expect("official Basic reference"),
    );
    let inspection = inspect_openfx_binary(product_executable(), &binary).unwrap();
    let input = cpu_contract_input();
    assert_ne!(
        input.width(),
        input.height(),
        "fixture distinguishes equal-area rasters"
    );
    let mut session = OpenFxFilterSession::prepare(
        product_executable(),
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
        input.width(),
        input.height(),
        input.format(),
        EffectProjectGeometry::new(input.width(), input.height(), SampleAspectRatio::SQUARE)
            .unwrap(),
        &mut || Ok(()),
    )
    .unwrap();
    let worker = session.worker_process_id();
    #[cfg(target_os = "linux")]
    assert_selected_product_worker_image(worker);
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let timing = cpu_contract_timing();
        let parameters = constant_parameters([("scale".into(), OpenFxParameterValue::Double(0.5))]);
        let domain = session
            .query_output_domain(
                &timing,
                &parameters,
                Some(&input),
                input.sampling(),
                &mut || Ok(()),
            )
            .unwrap();
        assert_eq!(
            domain.canonical_region(),
            [0., 0., input.width().into(), input.height().into()]
        );
        let first = session.take_feedback().unwrap();
        let original = (first.snapshot.native_owner(), first.snapshot.invocation());
        let wrong_shape = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(input.height(), input.width()),
            input.format(),
            input.sampling(),
            input.pixels().to_vec(),
        )
        .unwrap();
        let wrong_alpha = EffectFloatFrame::from_pixels(
            input.extent(),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::PremultipliedFloat,
            ),
            input.sampling(),
            input.pixels().to_vec(),
        )
        .unwrap();
        for invalid in [Some(&wrong_shape), Some(&wrong_alpha), None] {
            let result = session.query_output_domain(
                &timing,
                &parameters,
                invalid,
                input.sampling(),
                &mut || Ok(()),
            );
            assert!(
                matches!(result, Err(OpenFxHostError::Invalid(_))),
                "actual input must be refused: {result:?}"
            );
            assert!(
                session.take_feedback().is_none(),
                "no native invocation for invalid input"
            );
            let result =
                session.produce_image(&timing, &parameters, invalid, input.sampling(), &mut || {
                    Ok(())
                });
            assert!(
                matches!(result, Err(OpenFxHostError::Invalid(_))),
                "complete-image entry shares actual input admission: {result:?}"
            );
            assert!(session.take_feedback().is_none());
            let result = session.query_image_layout(
                &timing,
                &parameters,
                invalid,
                input.sampling(),
                &mut || Ok(()),
            );
            assert!(
                matches!(result, Err(OpenFxHostError::Invalid(_))),
                "layout query shares actual input admission: {result:?}"
            );
            assert!(session.take_feedback().is_none());
        }
        assert_eq!(session.worker_process_id(), worker);
        let mismatched_sampling = cpu_contract_sampling(2.0);
        let result = session.query_output_domain(
            &timing,
            &parameters,
            Some(&input),
            mismatched_sampling,
            &mut || Ok(()),
        );
        assert!(matches!(result, Err(OpenFxHostError::Invalid(_))));
        assert!(session.take_feedback().is_none());
        let recovered = session
            .query_output_domain(
                &timing,
                &parameters,
                Some(&input),
                input.sampling(),
                &mut || Ok(()),
            )
            .unwrap();
        assert_eq!(recovered, domain);
        let after = session.take_feedback().unwrap();
        assert_eq!(
            (after.snapshot.native_owner(), after.snapshot.invocation()),
            (original.0, original.1 + 1)
        );
        let layout = session
            .query_image_layout(
                &timing,
                &parameters,
                Some(&input),
                input.sampling(),
                &mut || Ok(()),
            )
            .unwrap();
        let layout_feedback = session.take_feedback().unwrap();
        assert_eq!(
            (
                layout_feedback.snapshot.native_owner(),
                layout_feedback.snapshot.invocation()
            ),
            (
                after.snapshot.native_owner(),
                after.snapshot.invocation() + 1
            )
        );
        let full = session
            .produce_image(
                &timing,
                &parameters,
                Some(&input),
                input.sampling(),
                &mut || Ok(()),
            )
            .unwrap();
        assert_eq!(full.domain(), domain);
        assert_eq!(full.layout(), layout);
        let (image, origin) = full.image().expect("official Basic returns actual full pixels");
        assert_eq!(origin, [0, 0]);
        assert_eq!(image.extent(), input.extent());
        assert_eq!(image.sampling(), input.sampling());
        assert_cpu_contract_pixels(image.pixels(), &input, 0.5, None);
        let feedback = session.take_feedback().unwrap();
        assert_eq!(
            (
                feedback.snapshot.native_owner(),
                feedback.snapshot.invocation()
            ),
            (
                layout_feedback.snapshot.native_owner(),
                layout_feedback.snapshot.invocation() + 1
            )
        );
        let output = session.render(&timing, &parameters, &input, &mut || Ok(())).unwrap();
        assert_cpu_contract_pixels(output.pixels(), &input, 0.5, None);
        assert_cpu_contract_pixels(full.image().unwrap().0.pixels(), &input, 0.5, None);
        assert_eq!(session.worker_process_id(), worker);
        let canceled = session.query_output_domain(
            &timing,
            &parameters,
            Some(&input),
            mismatched_sampling,
            &mut || Err(OpenFxHostError::Canceled),
        );
        assert!(
            matches!(canceled, Err(OpenFxHostError::Canceled)),
            "original owner stop precedes invalid input: {canceled:?}"
        );
    }));
    let cleanup = session.shutdown();
    if let Err(panic) = target {
        std::panic::resume_unwind(panic);
    }
    cleanup.expect("original Filter owner settles after query admission/recovery");
    original_bank_queries(&inspection, &input);
}

fn original_bank_queries(
    inspection: &mondrian_app::openfx_adapter::OpenFxBinaryInspection,
    input: &EffectFloatFrame,
) {
    use mondrian_effects::*;
    let identifier = "uk.co.thefoundry.BasicGainPlugin";
    let description = describe_openfx_filter(product_executable(), inspection, identifier).unwrap();
    let label = &description
        .parameters
        .iter()
        .find(|parameter| parameter.name == "scale")
        .unwrap()
        .label;
    let kind =
        register_selected_openfx_filter(product_executable(), inspection, identifier).unwrap();
    let mut author = instantiate_effect_node(kind.clone()).unwrap();
    let parameter = author
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.display_name == *label)
        .unwrap()
        .1
        .descriptor
        .parameter_id()
        .clone();
    author
        .set_static_value_by_parameter(
            &parameter,
            mondrian_core::automation::PropertyValue::Double(0.5),
        )
        .unwrap();
    let geometry =
        EffectProjectGeometry::new(input.width(), input.height(), SampleAspectRatio::SQUARE)
            .unwrap();
    let context = EffectFrameContext::new(
        Rational::new(24, 1),
        geometry,
        mondrian_core::TimelineTimeRange::new(
            mondrian_core::TimelineTime::ZERO,
            mondrian_core::TimelineTime::new(101, 24).unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        std::slice::from_ref(&author),
        &[],
        &[],
        &[],
        mondrian_core::WorkingColorSpace::LinearRec709,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap();
    let graph = program.evaluate(mondrian_core::TimelineTime::ZERO).unwrap();
    let node = graph
        .graph()
        .nodes
        .iter()
        .find(|node| {
            matches!(
                node.kind,
                EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. }
            )
        })
        .unwrap()
        .id;
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: 64 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    let mut control = EffectProcessorControl::uncancelled();
    let query = |bank: &mut EffectExecutionSession,
                 entering: Option<&EffectFloatFrame>,
                 control: &mut EffectProcessorControl<'_>| {
        bank.query_processor_image_layout_f32(
            &graph,
            node,
            entering.map(mondrian_effects::EffectFloatImageInput::Viewport),
            input.extent(),
            input.format(),
            input.sampling(),
            0,
            control,
        )
    };
    let layout = query(&mut bank, Some(input), &mut control).unwrap();
    assert_eq!(layout.raster(), Some((input.extent(), [0, 0])));
    assert_eq!(layout.format(), input.format());
    assert_eq!(layout.sampling(), input.sampling());
    let feedback = control.take_feedback().unwrap();
    let receipt = feedback.iter().next().unwrap();
    let owner = (
        receipt.feedback.owner,
        receipt.feedback.snapshot.native_owner(),
    );
    let serial = receipt.feedback.snapshot.invocation();
    let wrong_shape = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(input.height(), input.width()),
        input.format(),
        input.sampling(),
        input.pixels().to_vec(),
    )
    .unwrap();
    for invalid in [None, Some(&wrong_shape)] {
        let result = query(&mut bank, invalid, &mut control);
        assert!(
            matches!(
                result,
                Err(EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::InputUnavailable { .. }
                ))
            ),
            "actual input refused before native work: {result:?}"
        );
        assert!(control.take_feedback().unwrap().is_empty());
        assert_eq!(bank.diagnostics().processor_instances, 1);
    }
    assert_eq!(query(&mut bank, Some(input), &mut control).unwrap(), layout);
    let feedback = control.take_feedback().unwrap();
    let receipt = feedback.iter().next().unwrap();
    assert_eq!(
        (
            receipt.feedback.owner,
            receipt.feedback.snapshot.native_owner()
        ),
        owner
    );
    assert_eq!(receipt.feedback.snapshot.invocation(), serial + 1);
    let complete = bank
        .produce_processor_image_f32(
            &graph,
            node,
            Some(mondrian_effects::EffectFloatImageInput::Viewport(input)),
            input.extent(),
            input.format(),
            input.sampling(),
            0,
            &mut control,
        )
        .unwrap();
    assert_eq!(complete.layout(), layout);
    let (frame, origin) = complete.image().unwrap();
    assert_eq!(origin, [0, 0]);
    assert_cpu_contract_pixels(frame.pixels(), input, 0.5, None);
    let feedback = control.take_feedback().unwrap();
    let receipt = feedback.iter().next().unwrap();
    assert_eq!(
        (
            receipt.feedback.owner,
            receipt.feedback.snapshot.native_owner()
        ),
        owner
    );
    assert_eq!(receipt.feedback.snapshot.invocation(), serial + 2);
    let output = bank.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).unwrap();
    assert_cpu_contract_pixels(output.pixels(), input, 0.5, None);
    let feedback = control.take_feedback().unwrap();
    let receipt = feedback.iter().next().unwrap();
    assert_eq!(
        (
            receipt.feedback.owner,
            receipt.feedback.snapshot.native_owner()
        ),
        owner
    );
    assert_eq!(receipt.feedback.snapshot.invocation(), serial + 3);
    assert!(!effect_extension_runtime_status(&kind.key()).unwrap().disabled);
    bank.retire_processor_resources();
    assert_eq!(bank.diagnostics().processor_instances, 0);
}

#[test]
#[ignore = "requires normal Product and MONDRIAN_OPENFX_REFERENCE_BINARY=official Basic.ofx.bundle binary"]
fn official_basic_filter_preserves_sampling_pixels_and_identity_in_one_native_owner() {
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").expect("official Basic reference"),
    );
    let inspection = inspect_openfx_binary(product_executable(), &binary).unwrap();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    let mut session = OpenFxFilterSession::prepare(
        product_executable(),
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
        4,
        4,
        format,
        EffectProjectGeometry::new(10, 7, SampleAspectRatio::new(2, 1).unwrap()).unwrap(),
        &mut || Ok(()),
    )
    .unwrap();
    let worker = session.worker_process_id();
    #[cfg(target_os = "linux")]
    assert_selected_product_worker_image(worker);
    let mut identity = None;
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut invocation = 0;
        for scale in [
            [Rational::new(1, 2); 2],
            [Rational::new(3, 4), Rational::new(1, 2)],
            [Rational::new(1, 1); 2],
            [Rational::new(1, 2); 2],
        ] {
            let sampling =
                ImageSampling::new(SampleAspectRatio::new(3, 2).unwrap(), scale).unwrap();
            let input = EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(4, 4),
                format,
                sampling,
                (0..16).map(|i| [i as f32 / 16.0 - 0.25, 1.5, -0.5, 0.25]).collect(),
            )
            .unwrap();
            let original = input.clone();
            for gain in [0.5_f32, 1.0] {
                let parameters = constant_parameters([
                    (
                        "scale".into(),
                        OpenFxParameterValue::Double(f64::from(gain)),
                    ),
                    (
                        "scaleComponents".into(),
                        OpenFxParameterValue::Boolean(false),
                    ),
                ]);
                let timing = OpenFxRenderTiming {
                    frame: invocation as f64,
                    frame_rate: 24.0,
                    first_frame: 0.0,
                    last_frame: 12.0,
                };
                let output = session.render(&timing, &parameters, &input, &mut || Ok(())).unwrap();
                assert_eq!(output.sampling(), sampling);
                assert_eq!(output.extent(), input.extent());
                assert_eq!(output.format(), format);
                for (actual, source) in output.pixels().iter().zip(input.pixels()) {
                    assert_eq!(
                        actual.map(f32::to_bits),
                        source.map(|v| (v * gain).to_bits())
                    );
                }
                assert_eq!(input, original);
                let receipt = session.take_feedback().unwrap();
                let observed = (
                    receipt.owner,
                    receipt.origin,
                    receipt.snapshot.native_owner(),
                );
                if let Some(expected) = identity {
                    assert_eq!(observed, expected);
                }
                identity = Some(observed);
                invocation += 1;
                assert_eq!(receipt.snapshot.invocation(), invocation);
                assert_eq!(session.worker_process_id(), worker);
            }
        }
    }));
    let cleanup = session.shutdown();
    if let Err(panic) = target {
        std::panic::resume_unwind(panic);
    }
    cleanup.expect("original Filter child must settle after successful qualification");
}

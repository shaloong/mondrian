use super::*;

#[test]
#[ignore = "requires the Product worker and GeneratorProbe sparse_output mode"]
fn explicit_output_growth_preserves_live_views_and_retires_after_refusal() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
        "sparse_output"
    );
    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
    let par = mondrian_core::SampleAspectRatio::new(2, 1).unwrap();
    let sampling =
        mondrian_core::ImageSampling::new(par, [mondrian_core::Rational::new(1, 1); 2]).unwrap();
    let format = mondrian_effects::EffectValueFormat::new(
        mondrian_effects::EffectWorkingPrecision::Float32,
        mondrian_effects::EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::PremultipliedFloat,
    );
    let mut session = OpenFxFilterSession::prepare_generator(
        &product,
        &inspection,
        "org.mondrian.fixture.ofx-generator",
        3,
        2,
        format,
        EffectProjectGeometry::new(3, 2, par).unwrap(),
        &mut || Ok(()),
    )
    .unwrap();
    let render = |session: &mut OpenFxFilterSession, frame, limit, charges: &mut Vec<usize>| {
        session.generate_observed_with_memory(
            &OpenFxRenderTiming {
                frame,
                frame_rate: 24.,
                first_frame: 0.,
                last_frame: 4.,
            },
            sampling,
            &BTreeMap::new(),
            None,
            mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            &mut |required| {
                charges.push(required);
                Ok(required <= limit)
            },
            &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
        )
    };
    let mut visible = Vec::new();
    let before = render(&mut session, 0., usize::MAX, &mut visible).unwrap();
    let owner = session.take_feedback().unwrap().snapshot.native_owner();
    let visible_limit = *visible.last().unwrap();
    let mut expanded = Vec::new();
    let after = render(&mut session, 1., usize::MAX, &mut expanded).unwrap();
    assert_eq!(after.pixels(), before.pixels());
    assert!(after.pixels().iter().all(|pixel| *pixel == [0.25, 0.5, 0.75, 1.0]));
    assert_eq!(
        session.take_feedback().unwrap().snapshot.native_owner(),
        owner
    );
    assert_eq!(&expanded[..visible.len()], &visible);
    assert_eq!(expanded.len(), visible.len() + 2);
    assert!(expanded[visible.len() - 1..].windows(2).all(|window| window[0] < window[1]));

    let mut denied = Vec::new();
    let Err(OpenFxHostError::OutputGrowthRefused { required_bytes }) =
        render(&mut session, 2., visible_limit, &mut denied)
    else {
        panic!("explicit Output growth must return the actual in-render budget refusal");
    };
    assert_eq!(required_bytes, *denied.last().unwrap());
    assert_eq!(&denied[..visible.len()], &visible);
    assert!(required_bytes > visible_limit);
    assert!(session.take_feedback().is_none());
    assert_eq!(session.process.state, ProcessState::Settled);
}

#[test]
#[ignore = "requires the Product worker and Natron 2.5.0 Transform 1.0"]
fn published_transform_large_domain_preserves_viewport_pixels_and_owner() {
    use mondrian_core::{ColorFrameAlpha, ImageSampling, SampleAspectRatio};
    use mondrian_effects::{
        EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
    };

    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TRANSFORM_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
    let identifier = "net.sf.openfx.TransformPlugin";
    let plugin = inspection.unique_plugin(identifier).unwrap();
    assert_eq!((plugin.version_major, plugin.version_minor), (1, 0));

    let (width, height) = (1920u32, 1080u32);
    let extent = EffectFrameExtent::new(width, height);
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    );
    let sampling = ImageSampling::UNIT_SQUARE;
    let input = EffectFloatFrame::from_pixels(
        extent,
        format,
        sampling,
        (0..height)
            .flat_map(|y| {
                (0..width)
                    .map(move |x| [x as f32 / width as f32, y as f32 / height as f32, 0.25, 1.0])
            })
            .collect(),
    )
    .unwrap();
    let domain_limit = std::mem::size_of_val(input.pixels()) * 2;
    let project = EffectProjectGeometry::new(width, height, SampleAspectRatio::SQUARE).unwrap();
    let mut session = OpenFxFilterSession::prepare(
        &product,
        &inspection,
        identifier,
        width,
        height,
        format,
        project,
        &mut || Ok(()),
    )
    .unwrap();
    let timing = OpenFxRenderTiming {
        frame: 4.0,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 24.0,
    };
    let gui = mondrian_effects::EffectProcessorGuiAdmission::CLOSED;
    let mut parameters = BTreeMap::from([
        (
            "center".into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double2([
                f64::from(width) / 2.0,
                f64::from(height) / 2.0,
            ])),
        ),
        (
            "translate".into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double2([120., 0.])),
        ),
        (
            "scale".into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double2([1., 1.])),
        ),
        (
            "uniform".into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false)),
        ),
        (
            "filter".into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Choice(0)),
        ),
        (
            "black_outside".into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(true)),
        ),
    ]);
    let mut observe = |_: OpenFxRenderObservation<'_>| {
        Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
    };
    let mut observed_peak = 0;
    let first = session
        .render_observed_with_memory(
            &timing,
            &parameters,
            &input,
            None,
            gui,
            &mut |required| {
                observed_peak = observed_peak.max(required);
                Ok(required <= domain_limit)
            },
            &mut observe,
        )
        .unwrap();
    assert_eq!(first.extent(), extent);
    let owner = session.take_feedback().unwrap().snapshot.native_owner();
    let pid = session.worker_process_id();

    parameters.insert(
        "scale".into(),
        OpenFxParameterBinding::constant(OpenFxParameterValue::Double2([3.5, 1.0])),
    );
    let layout = session
        .query_image_layout_with_owner(
            &timing,
            &parameters,
            Some(mondrian_effects::EffectFloatImageInput::Viewport(&input)),
            sampling,
            None,
            None,
            gui,
            &mut source_input::ClosureOwner {
                observe: &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
                memory: &mut |_| Ok(true),
            },
        )
        .unwrap();
    let rod = layout.domain().pixel_region();
    assert!(rod[2] - rod[0] > 3 * width as i32);
    assert!(rod[3] - rod[1] >= height as i32);
    let mut reduced_peak = 0;
    let recovered = session
        .render_observed_with_memory(
            &timing,
            &parameters,
            &input,
            None,
            gui,
            &mut |required| {
                reduced_peak = reduced_peak.max(required);
                Ok(required <= domain_limit)
            },
            &mut observe,
        )
        .unwrap();
    let mut rejected_peak = 0;
    let denied = session.render_observed_with_memory(
        &timing,
        &parameters,
        &input,
        None,
        gui,
        &mut |required| {
            rejected_peak = rejected_peak.max(required);
            Ok(required < reduced_peak)
        },
        &mut observe,
    );
    let Err(OpenFxHostError::PreflightBudgetRefused { required_bytes, feedback }) = denied else {
        panic!("the working ledger must refuse a grant below the observed requirement");
    };
    assert_eq!(required_bytes, rejected_peak);
    assert_eq!(feedback.snapshot.native_owner(), owner);
    assert_eq!(required_bytes, reduced_peak);
    let dense_regional_bytes =
        (rod[2] - rod[0]) as usize * (rod[3] - rod[1]) as usize * size_of::<[f32; 4]>()
            + domain_limit;
    let mut deliver_region = |limit, requests: &mut Vec<usize>| {
        session.produce_image_with_owner(
            &timing,
            &parameters,
            Some(mondrian_effects::EffectFloatImageInput::Viewport(&input)),
            sampling,
            None,
            None,
            gui,
            Some([0, 0, width as i32, height as i32]),
            &mut source_input::ClosureOwner {
                observe: &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
                memory: &mut |bytes| {
                    requests.push(bytes);
                    Ok(bytes <= limit)
                },
            },
        )
    };
    let mut regional_requests = Vec::new();
    let region = deliver_region(dense_regional_bytes - 1, &mut regional_requests).unwrap();
    let regional_peak = *regional_requests.iter().max().unwrap();
    let mut refused_regional_requests = Vec::new();
    let Err(OpenFxHostError::PreflightBudgetRefused { required_bytes, feedback }) =
        deliver_region(regional_peak - 1, &mut refused_regional_requests)
    else {
        panic!("refuse regional staging before Render");
    };
    assert_eq!(required_bytes, regional_peak);
    assert_eq!(feedback.snapshot.native_owner(), owner);
    assert_eq!(refused_regional_requests.last(), Some(&regional_peak));
    let retried_region = deliver_region(regional_peak, &mut Vec::new()).unwrap();
    assert_eq!(region.domain().pixel_region(), rod);
    let (regional, origin) = region.image().unwrap();
    assert_eq!(origin, [0, 0]);
    assert_eq!(regional.extent(), extent);
    assert_eq!(regional.pixels(), recovered.pixels());
    assert_eq!(
        retried_region.image().unwrap().0.pixels(),
        regional.pixels()
    );
    assert_ne!(first.pixels(), recovered.pixels());
    assert_eq!(
        session.take_feedback().unwrap().snapshot.native_owner(),
        owner
    );
    assert_eq!(session.worker_process_id(), pid);
    session.shutdown().unwrap();
    println!("Transform viewport baseline={observed_peak} tiled={reduced_peak} limit={domain_limit} regional={regional_peak} dense_regional={dense_regional_bytes} rod={rod:?}");
}

#[test]
#[ignore = "requires current Product and GeneratorProbe image_domain mode under the native supervisor"]
fn native_domain_allocation_is_authorized_before_dsp_and_refusal_preserves_owner() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
        "image_domain"
    );
    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
    let format = mondrian_effects::EffectValueFormat::new(
        mondrian_effects::EffectWorkingPrecision::Float32,
        mondrian_effects::EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::PremultipliedFloat,
    );
    let geometry = mondrian_effects::EffectProjectGeometry::new(
        3,
        2,
        mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
    )
    .unwrap();
    let mut session = OpenFxFilterSession::prepare_generator(
        &product,
        &inspection,
        "org.mondrian.fixture.ofx-generator",
        3,
        2,
        format,
        geometry,
        &mut || Ok(()),
    )
    .unwrap();
    let timing = |frame| OpenFxRenderTiming {
        frame,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 12.0,
    };
    let sampling = mondrian_core::ImageSampling::new(
        mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
        [mondrian_core::Rational::new(1, 1); 2],
    )
    .unwrap();
    let action_path =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_ACTION_LOG").unwrap());
    let renders = || {
        std::fs::read_to_string(&action_path)
            .unwrap()
            .lines()
            .filter(|line| *line == "OfxImageEffectActionRender")
            .count()
    };
    let pid = session.worker_process_id();
    let owner = session.processor_owner();
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        session
            .generate_observed_with_memory(
                &timing(3.0),
                sampling,
                &BTreeMap::new(),
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut |_| panic!("full viewport needs no additional memory"),
                &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
            )
            .unwrap();
        let initial = session.take_feedback().unwrap().snapshot;
        let before = session.viewport.as_ref().unwrap().mapping[..session.frame_bytes].to_vec();
        let before_renders = renders();
        let thread = std::thread::current().id();
        let mut requests = Vec::new();
        let denied = session.generate_observed_with_memory(
            &timing(1.0),
            sampling,
            &BTreeMap::new(),
            None,
            mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            &mut |bytes| {
                assert_eq!(std::thread::current().id(), thread);
                requests.push(bytes);
                Ok(bytes <= 319)
            },
            &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
        );
        let Err(OpenFxHostError::PreflightBudgetRefused { required_bytes, feedback }) = denied
        else {
            panic!("typed preflight budget refusal required")
        };
        assert_eq!(required_bytes, 320, "complete5x4 FloatRGBA image");
        assert_eq!(feedback.snapshot.native_owner(), initial.native_owner());
        assert_eq!(feedback.snapshot.invocation(), initial.invocation() + 1);
        assert_eq!(
            &session.viewport.as_ref().unwrap().mapping[..session.frame_bytes],
            &before
        );
        assert_eq!(
            renders(),
            before_renders,
            "refused allocation cannot begin DSP"
        );
        let accepted = session
            .generate_observed_with_memory(
                &timing(1.0),
                sampling,
                &BTreeMap::new(),
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut |bytes| {
                    requests.push(bytes);
                    Ok(bytes <= 320)
                },
                &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
            )
            .unwrap();
        assert_eq!(requests, vec![320, 320]);
        assert_eq!(
            accepted.format().alpha(),
            mondrian_core::ColorFrameAlpha::Opaque
        );
        for (index, pixel) in accepted.pixels().iter().enumerate() {
            let expected = [
                (index % 3 + 4) as f32 / 16.0,
                (1 - index / 3 + 3) as f32 / 8.0,
                1.0 / 16.0,
                1.0,
            ];
            assert_eq!(pixel.map(f32::to_bits), expected.map(f32::to_bits));
        }
        let final_feedback = session.take_feedback().unwrap().snapshot;
        assert_eq!(final_feedback.native_owner(), initial.native_owner());
        assert_eq!(final_feedback.invocation(), initial.invocation() + 2);
        assert_eq!(renders(), before_renders + 1);
        assert_eq!(session.worker_process_id(), pid);
        assert_eq!(session.processor_owner(), owner);
        let empty = session
            .generate_observed_with_memory(
                &timing(2.0),
                sampling,
                &BTreeMap::new(),
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut |_| panic!("empty support needs no additional memory"),
                &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
            )
            .unwrap();
        assert!(empty.pixels().iter().all(|pixel| *pixel == [0.0; 4]));
        assert_eq!(renders(), before_renders + 1);

        // Both times report the same 5x4 RoD. Frame 1 also asks for a wider
        // explicit view; frame 12 consumes only the 3x2 Render window.
        for (frame, pixels_cleared) in [(12.0, 3 * 2), (1.0, 5 * 4), (12.0, 3 * 2)] {
            let mut diagnostic = OpenFxRenderDiagnostic::default();
            let output = session
                .render_owned(
                    &timing(frame),
                    &BTreeMap::new(),
                    FrameRequest::processor_image(
                        None,
                        mondrian_effects::EffectFrameExtent::new(3, 2),
                        format,
                        sampling,
                        None,
                    ),
                    None,
                    RenderObservation {
                        owner: &mut source_input::ClosureOwner {
                            observe: &mut |_| {
                                Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                            },
                            memory: &mut |bytes| Ok(bytes == 320),
                        },
                        gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                        probe: &mut diagnostic,
                    },
                    reserve_native_output,
                )
                .unwrap();
            let bytes = pixels_cleared * std::mem::size_of::<[f32; 4]>() as u64;
            assert_eq!(diagnostic.child.unwrap().output_clear_bytes(), Some(bytes));
            assert!(output.pixels().iter().all(|pixel| pixel[2] == frame as f32 / 16.0));
            assert_eq!(session.processor_owner(), owner);
        }
    }));
    let shutdown = session.shutdown();
    drop(session);
    if let Err(panic) = target {
        std::panic::resume_unwind(panic);
    }
    shutdown.unwrap();
}

#[test]
#[ignore = "requires current Product and GeneratorProbe untiled_image_domain mode under the native supervisor"]
fn native_graph_budget_refusal_retains_bank_owner_and_definition() {
    use mondrian_effects::*;
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
        "untiled_image_domain"
    );
    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
    let kind = crate::openfx_effect::register_selected_openfx_generator(
        &product,
        &inspection,
        "org.mondrian.fixture.ofx-generator",
    )
    .unwrap();
    let effect = instantiate_effect_node(kind.clone()).unwrap();
    let geometry =
        EffectProjectGeometry::new(3, 2, mondrian_core::SampleAspectRatio::new(2, 1).unwrap())
            .unwrap();
    let sampling = mondrian_core::ImageSampling::new(
        mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
        [mondrian_core::Rational::new(1, 1); 2],
    )
    .unwrap();
    let context = EffectFrameContext::new(
        mondrian_core::Rational::FPS_24,
        geometry,
        mondrian_core::TimelineTimeRange::new(
            mondrian_core::TimelineTime::ZERO,
            mondrian_core::TimelineTime::new(13, 24).unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[effect],
        &[],
        &[],
        &[],
        mondrian_core::WorkingColorSpace::LinearRec709,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::PremultipliedFloat,
    );
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: 128 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(128 * 1024 * 1024)
    });
    let action_path =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_ACTION_LOG").unwrap());
    let counts = || {
        let text = std::fs::read_to_string(&action_path).unwrap_or_default();
        [
            "OfxImageEffectActionBeginSequenceRender",
            "OfxImageEffectActionRender",
            "OfxImageEffectActionEndSequenceRender",
        ]
        .map(|name| text.lines().filter(|line| *line == name).count())
    };
    let mut owner = None;
    let mut invocation = 0;
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for frame in [3, 11, 1] {
            let graph =
                program.evaluate(mondrian_core::TimelineTime::new(frame, 24).unwrap()).unwrap();
            let before = counts();
            let mut control = EffectProcessorControl::uncancelled();
            let result = session.generate_compiled_rgba_f32(
                EffectFrameExtent::new(3, 2),
                format,
                sampling,
                &graph,
                -999,
                &mut control,
            );
            if frame == 11 {
                assert!(
                    matches!(result,Err(EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::CustomProcessorBudgetExceeded {required_bytes,budget_bytes,..}
                )) if required_bytes>budget_bytes && budget_bytes<=128*1024*1024)
                );
                assert_eq!(
                    counts(),
                    before,
                    "oversized transient demand cannot Begin/Render/End"
                );
                let status = effect_extension_runtime_status(&kind.key()).unwrap();
                assert!(!status.disabled);
                assert_eq!(status.last_error, None);
            } else {
                let output = result.unwrap();
                assert_eq!(
                    output.format().alpha(),
                    mondrian_core::ColorFrameAlpha::Opaque
                );
                for (index, pixel) in output.pixels().iter().enumerate() {
                    let expected = [
                        (index % 3 + 4) as f32 / 16.0,
                        (1 - index / 3 + 3) as f32 / 8.0,
                        frame as f32 / 16.0,
                        1.0,
                    ];
                    assert_eq!(pixel.map(f32::to_bits), expected.map(f32::to_bits));
                }
                assert_eq!(counts(), before.map(|count| count + 1));
            }
            let feedback =
                control.take_feedback().expect("actual feedback survives preflight refusal");
            assert_eq!(feedback.len(), 1);
            let receipt = feedback.iter().next().unwrap();
            assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
            let actual = (
                receipt.feedback.owner,
                receipt.feedback.origin,
                receipt.feedback.snapshot.native_owner(),
            );
            if let Some(expected) = owner {
                assert_eq!(actual, expected);
            } else {
                owner = Some(actual);
            }
            assert!(receipt.feedback.snapshot.invocation() > invocation);
            invocation = receipt.feedback.snapshot.invocation();
            assert_eq!(session.diagnostics().processor_instances, 1);
        }
    }));
    session.retire_processor_resources();
    assert_eq!(session.diagnostics().processor_instances, 0);
    if let Err(panic) = target {
        std::panic::resume_unwind(panic);
    }
}

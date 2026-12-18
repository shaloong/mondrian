//! Native full-RoD images placed into the existing fixed Effects viewport.
use super::*;
use mondrian_core::{ColorFrameAlpha, ExecutionCancellationToken};
use mondrian_effects::{
    EffectColorDomain, EffectProjectGeometry, EffectValueFormat, EffectWorkingPrecision,
};

fn format(alpha: ColorFrameAlpha) -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        alpha,
    )
}

#[test]
#[ignore = "requires rebuilt v13 Product and GeneratorProbe image_domain mode"]
fn native_full_rod_source_free_graph_preserves_alpha_transitions_and_owner() {
    use mondrian_effects::{
        EffectExecutionSession, EffectExecutionSessionConfig, EffectFrameExtent,
        EffectProcessorControl,
    };
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
        "image_domain"
    );
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
    let inspection = inspect_openfx_binary(product_executable(), &binary).unwrap();
    let kind = mondrian_app::openfx_effect::register_selected_openfx_generator(
        product_executable(),
        &inspection,
        "org.mondrian.fixture.ofx-generator",
    )
    .unwrap();
    let effect = instantiate_effect_node(kind).unwrap();
    let context = EffectFrameContext::new(
        Rational::FPS_24,
        owner_geometry(),
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(13, 24).unwrap()).unwrap(),
    )
    .unwrap();
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[effect],
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap();
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: 512 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    let mut owner = None;
    let mut invocation = 0;
    for frame in [0, 1, 2, 3, 4, 5, 0] {
        let graph = program.evaluate(TimelineTime::new(frame, 24).unwrap()).unwrap();
        let mut control = EffectProcessorControl::uncancelled();
        let output = session
            .generate_compiled_rgba_f32(
                EffectFrameExtent::new(3, 2),
                format(ColorFrameAlpha::PremultipliedFloat),
                cpu_contract_sampling(2.0),
                &graph,
                -999,
                &mut control,
            )
            .unwrap();
        let partial = frame == 0 || frame == 4;
        let empty = frame == 2;
        assert_eq!(
            output.format(),
            format(if partial || empty {
                ColorFrameAlpha::StraightFloat
            } else {
                ColorFrameAlpha::Opaque
            })
        );
        for (index, actual) in output.pixels().iter().enumerate() {
            let x = index % 3;
            let y = 1 - index / 3;
            let expected = if empty || (partial && x == 0) {
                [0.0; 4]
            } else {
                [
                    (x + 4) as f32 / 16.0,
                    (y + 3) as f32 / 8.0,
                    frame as f32 / 16.0,
                    1.0,
                ]
            };
            assert_eq!(
                actual.map(f32::to_bits),
                expected.map(f32::to_bits),
                "Graph frame{frame}/pixel{index}"
            );
        }
        let batch = control.take_feedback().unwrap();
        assert_eq!(batch.len(), 1);
        let receipt = batch.iter().next().unwrap();
        assert_eq!(
            receipt.preparation.input_role,
            mondrian_effects::EffectFloatProcessorInputRole::NoImage
        );
        let snapshot = &receipt.feedback.snapshot;
        let native = (
            receipt.feedback.owner,
            receipt.feedback.origin,
            snapshot.native_owner(),
        );
        if let Some(previous) = owner {
            assert_eq!(native, previous);
        } else {
            owner = Some(native);
        }
        assert!(snapshot.invocation() > invocation);
        invocation = snapshot.invocation();
    }
    session.retire_processor_resources();
    assert_eq!(session.diagnostics().processor_instances, 0);
}

fn timing(frame: f64) -> OpenFxRenderTiming {
    OpenFxRenderTiming {
        frame,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 12.0,
    }
}
fn owner_geometry() -> EffectProjectGeometry {
    EffectProjectGeometry::new(3, 2, SampleAspectRatio::new(2, 1).unwrap()).unwrap()
}

#[test]
#[ignore = "requires normal Product and GeneratorProbe rounding_domain mode"]
fn native_fractional_output_domains_enclose_pixels_and_preserve_graph_owner() {
    use mondrian_effects::{
        EffectExecutionSession, EffectExecutionSessionConfig, EffectFrameExtent,
        EffectProcessorControl,
    };
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
        "rounding_domain"
    );
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
    let inspection = inspect_openfx_binary(product_executable(), &binary).unwrap();
    let kind = mondrian_app::openfx_effect::register_selected_openfx_generator(
        product_executable(),
        &inspection,
        "org.mondrian.fixture.ofx-generator",
    )
    .unwrap();
    let context = EffectFrameContext::new(
        Rational::FPS_24,
        owner_geometry(),
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(13, 24).unwrap()).unwrap(),
    )
    .unwrap();
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[instantiate_effect_node(kind).unwrap()],
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        context,
        &LutPreparationCache::uncached(),
    )
    .unwrap();
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: 512 * 1024 * 1024,
        ..EffectExecutionSessionConfig::uncached(512 * 1024 * 1024)
    });
    let domains = [
        [0, 0, 2, 1],
        [0, 0, 1, 2],
        [-2, 0, 2, 1],
        [0, -2, 1, 2],
        [1, 0, 3, 2],
    ];
    let mut owner = None;
    let mut invocation = 0;
    for frame in [0, 1, 2, 3, 4, 0] {
        let scale = match frame {
            0 | 2 => [Rational::new(6, 1), Rational::new(1, 1)],
            1 | 3 => [Rational::new(1, 1), Rational::new(3, 1)],
            _ => [Rational::new(3, 4), Rational::new(1, 2)],
        };
        let sampling =
            mondrian_core::ImageSampling::new(SampleAspectRatio::new(2, 1).unwrap(), scale)
                .unwrap();
        let graph = program.evaluate(TimelineTime::new(frame, 24).unwrap()).unwrap();
        let mut control = EffectProcessorControl::uncancelled();
        let output = session
            .generate_compiled_rgba_f32(
                EffectFrameExtent::new(3, 2),
                format(ColorFrameAlpha::PremultipliedFloat),
                sampling,
                &graph,
                -999,
                &mut control,
            )
            .unwrap();
        assert_eq!(output.sampling(), sampling);
        assert_eq!(output.format(), format(ColorFrameAlpha::StraightFloat));
        let [left, bottom, right, top] = domains[frame as usize];
        for (index, actual) in output.pixels().iter().enumerate() {
            let x = (index % 3) as i32;
            let y = 1 - (index / 3) as i32;
            let expected = if x >= left && x < right && y >= bottom && y < top {
                [
                    (x + 4) as f32 / 16.0,
                    (y + 3) as f32 / 8.0,
                    frame as f32 / 16.0,
                    1.0,
                ]
            } else {
                [0.0; 4]
            };
            assert_eq!(
                actual.map(f32::to_bits),
                expected.map(f32::to_bits),
                "frame{frame}/pixel{index}"
            );
        }
        let batch = control.take_feedback().unwrap();
        assert_eq!(batch.len(), 1);
        let receipt = batch.iter().next().unwrap();
        assert_eq!(
            receipt.preparation.input_role,
            mondrian_effects::EffectFloatProcessorInputRole::NoImage
        );
        let native = (
            receipt.feedback.owner,
            receipt.feedback.origin,
            receipt.feedback.snapshot.native_owner(),
        );
        assert_eq!(*owner.get_or_insert(native), native);
        assert!(receipt.feedback.snapshot.invocation() > invocation);
        invocation = receipt.feedback.snapshot.invocation();
    }
    session.retire_processor_resources();
    assert_eq!(session.diagnostics().processor_instances, 0);

    // The Output clip opts out of tiles. Its full Render window is checked
    // by the fixture while only the clamped one-pixel result is published.
    let mut direct = OpenFxFilterSession::prepare_generator(
        product_executable(),
        &inspection,
        "org.mondrian.fixture.ofx-generator",
        3,
        2,
        format(ColorFrameAlpha::PremultipliedFloat),
        owner_geometry(),
        &mut || Ok(()),
    )
    .unwrap();
    let sampling = mondrian_core::ImageSampling::new(
        SampleAspectRatio::new(2, 1).unwrap(),
        [Rational::new(6, 1), Rational::new(1, 1)],
    )
    .unwrap();
    let output = direct.produce_image_region(
        &timing(0.0),
        &BTreeMap::new(),
        None,
        sampling,
        [1, 0, 4, 1],
        &mut || Ok(()),
    );
    direct.shutdown().unwrap();
    let output = output.unwrap();
    assert_eq!(output.domain().pixel_region(), [0, 0, 2, 1]);
    assert_eq!(output.pixel_bounds(), [1, 0, 2, 1]);
    let (image, origin) = output.image().unwrap();
    assert_eq!(origin, [1, 1]);
    assert_eq!(image.pixels(), &[[5.0 / 16.0, 3.0 / 8.0, 0.0, 1.0]]);
}

#[test]
#[ignore = "requires rebuilt Product and GeneratorProbe in image_domain or viewport_window mode"]
fn native_full_rod_preserves_pixel_bounds_placement_empty_default_and_refusal() {
    let mode = std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap();
    assert!(matches!(mode.as_str(), "image_domain" | "viewport_window"));
    let action_log =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_ACTION_LOG").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
    let inspection = inspect_openfx_binary(product_executable(), &binary).unwrap();
    let token = ExecutionCancellationToken::new();
    let prepare = || {
        OpenFxFilterSession::prepare_generator(
            product_executable(),
            &inspection,
            "org.mondrian.fixture.ofx-generator",
            3,
            2,
            format(ColorFrameAlpha::PremultipliedFloat),
            owner_geometry(),
            &mut checkpoint(&token),
        )
        .unwrap()
    };
    let mut direct = prepare();
    let pid = direct.worker_process_id();
    let identity = direct.processor_owner();
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // The viewport mode gives frame 2 nonempty support outside the viewport.
        for frame in [0, 1, 2, 3, 4, 5, 0, 2, 1] {
            let before = std::fs::metadata(&action_log).unwrap().len() as usize;
            let output = direct
                .generate(
                    &timing(f64::from(frame)),
                    cpu_contract_sampling(2.0),
                    &BTreeMap::new(),
                    &mut checkpoint(&token),
                )
                .unwrap();
            let log = std::fs::read_to_string(&action_log).unwrap();
            let actions = &log[before..];
            for action in [
                "OfxImageEffectActionGetRegionsOfInterest",
                "OfxImageEffectActionBeginSequenceRender",
                "OfxImageEffectActionRender",
                "OfxImageEffectActionEndSequenceRender",
            ] {
                assert_eq!(
                    actions.lines().filter(|line| *line == action).count(),
                    usize::from(frame != 2),
                    "{mode}/frame{frame}/{action}"
                );
            }
            let partial = frame == 0 || frame == 4;
            let empty = frame == 2;
            assert_eq!(
                output.format(),
                format(if partial || empty {
                    ColorFrameAlpha::StraightFloat
                } else {
                    ColorFrameAlpha::Opaque
                })
            );
            for (index, actual) in output.pixels().iter().enumerate() {
                let x = index % 3;
                let y = 1 - index / 3;
                let expected = if empty || (partial && x == 0) {
                    [0.0; 4]
                } else {
                    [
                        (x + 4) as f32 / 16.0,
                        (y + 3) as f32 / 8.0,
                        frame as f32 / 16.0,
                        1.0,
                    ]
                };
                assert_eq!(
                    actual.map(f32::to_bits),
                    expected.map(f32::to_bits),
                    "frame{frame}/pixel{index}"
                );
            }
            assert_eq!(direct.worker_process_id(), pid);
            assert_eq!(direct.processor_owner(), identity);
        }
    }));
    let shutdown = direct.shutdown();
    drop(direct);
    if let Err(panic) = target {
        std::panic::resume_unwind(panic);
    }
    shutdown.unwrap();
    // Each malformed/unsupported native domain gets its own owner: failed DSP
    // must not be relabelled as a reusable session or an accepted black frame.
    for frame in [6, 7, 8, 9, 10] {
        let mut bad = prepare();
        let result = bad.generate(
            &timing(f64::from(frame)),
            cpu_contract_sampling(2.0),
            &BTreeMap::new(),
            &mut checkpoint(&token),
        );
        assert!(
            result.is_err(),
            "invalid/unbounded domain frame{frame} published pixels"
        );
        bad.shutdown().unwrap();
    }
}

#[test]
#[ignore = "requires rebuilt v13 Product and published Natron-2.3.16-beta3 Misc.ofx"]
fn published_constant_finite_rod_places_transparency_and_preserves_resident_owner() {
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").unwrap());
    let inspection = inspect_openfx_binary(product_executable(), &binary).unwrap();
    let description = mondrian_app::openfx_host::describe_openfx_generator(
        product_executable(),
        &inspection,
        "net.sf.openfx.ConstantPlugin",
    )
    .unwrap();
    let extent = description.parameters.iter().find(|p| p.name == "extent").unwrap();
    let size_choice = extent
        .choices
        .iter()
        .find(|choice| choice.label == "Size")
        .expect("actual published Size extent option")
        .key
        .parse()
        .unwrap();
    let token = ExecutionCancellationToken::new();
    let mut direct = OpenFxFilterSession::prepare_generator(
        product_executable(),
        &inspection,
        "net.sf.openfx.ConstantPlugin",
        3,
        2,
        format(ColorFrameAlpha::PremultipliedFloat),
        owner_geometry(),
        &mut checkpoint(&token),
    )
    .unwrap();
    let pid = direct.worker_process_id();
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Exact pixel-aligned canonical boxes at PAR2; negative origin forces a
        // complete image beyond the viewport rather than a partial tile.
        for (origin, size, first_column) in [
            ([2.0, 0.0], [4.0, 2.0], 1),
            ([-2.0, -1.0], [10.0, 4.0], 0),
            ([2.0, 0.0], [4.0, 2.0], 1),
        ] {
            let mut parameters = constant_parameters([
                ("extent".into(), OpenFxParameterValue::Choice(size_choice)),
                ("bottomLeft".into(), OpenFxParameterValue::Double2(origin)),
                ("size".into(), OpenFxParameterValue::Double2(size)),
                (
                    "color".into(),
                    OpenFxParameterValue::Rgba([0.125, 0.25, 0.375, 0.5]),
                ),
            ]);
            if description.parameters.iter().any(|p| p.name == "reformat") {
                parameters.insert(
                    "reformat".into(),
                    OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false)),
                );
            }
            let output = direct
                .generate(
                    &timing(0.0),
                    cpu_contract_sampling(2.0),
                    &parameters,
                    &mut checkpoint(&token),
                )
                .unwrap();
            assert_eq!(output.format(), format(ColorFrameAlpha::PremultipliedFloat));
            for (index, actual) in output.pixels().iter().enumerate() {
                let expected: [f32; 4] = if index % 3 < first_column {
                    [0.0; 4]
                } else {
                    [0.125, 0.25, 0.375, 0.5]
                };
                assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
            }
            assert_eq!(direct.worker_process_id(), pid);
            if origin[0] < 0.0 {
                let regional = direct
                    .produce_image_region(
                        &timing(0.0),
                        &parameters,
                        None,
                        cpu_contract_sampling(2.0),
                        [1, -2, 5, 1],
                        &mut || Ok(()),
                    )
                    .unwrap();
                assert_eq!(regional.domain().pixel_region(), [-1, -1, 4, 3]);
                assert_eq!(regional.pixel_bounds(), [1, -1, 4, 1]);
                let (pixels, origin) = regional.image().unwrap();
                assert_eq!(origin, [1, 1]);
                assert_eq!(pixels.pixels(), &[[0.125, 0.25, 0.375, 0.5]; 6]);
                assert_eq!(direct.worker_process_id(), pid);
            }
        }
    }));
    let shutdown = direct.shutdown();
    drop(direct);
    if let Err(panic) = target {
        std::panic::resume_unwind(panic);
    }
    shutdown.unwrap();
}

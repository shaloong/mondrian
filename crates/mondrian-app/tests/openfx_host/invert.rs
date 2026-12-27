//! Published OpenFX-Misc Invert 2.0 through the original Product owner.
use super::*;
use mondrian_effects::{
    EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
};

const IDENTIFIER: &str = "net.sf.openfx.Invert";
const RED: &str = "NatronOfxParamProcessR";
const GREEN: &str = "NatronOfxParamProcessG";
const BLUE: &str = "NatronOfxParamProcessB";
const ALPHA: &str = "NatronOfxParamProcessA";

const INPUT: [[f32; 4]; 6] = [
    [0.125, 0.25, 0.75, 0.25],
    [0.5, 0.375, 0.875, 0.75],
    [0.0, 1.0, 0.5, 1.0],
    [0.25, 0.75, 0.125, 0.75],
    [0.875, 0.5, 0.375, 0.25],
    [1.0, 0.0, 0.25, 1.0],
];

// Independent Float32 literals: RGB = 1 - input, alpha unchanged. The pinned
// upstream Invert.cpp:258-262 performs this with premult=false/mix=1/no Mask.
// Non-half alpha also distinguishes our explicit A=false from its true default.
const INVERTED_BITS: [[u32; 4]; 6] = [
    [0x3f600000, 0x3f400000, 0x3e800000, 0x3e800000],
    [0x3f000000, 0x3f200000, 0x3e000000, 0x3f400000],
    [0x3f800000, 0x00000000, 0x3f000000, 0x3f800000],
    [0x3f400000, 0x3e800000, 0x3f600000, 0x3f400000],
    [0x3e000000, 0x3f000000, 0x3f200000, 0x3e800000],
    [0x00000000, 0x3f800000, 0x3f400000, 0x3f800000],
];
const RED_UNCHANGED_BITS: [[u32; 4]; 6] = [
    [0x3e000000, 0x3f400000, 0x3e800000, 0x3e800000],
    [0x3f000000, 0x3f200000, 0x3e000000, 0x3f400000],
    [0x00000000, 0x00000000, 0x3f000000, 0x3f800000],
    [0x3e800000, 0x3e800000, 0x3f600000, 0x3f400000],
    [0x3f600000, 0x3f000000, 0x3f200000, 0x3e800000],
    [0x3f800000, 0x3f800000, 0x3f400000, 0x3f800000],
];

#[test]
#[ignore = "requires current Product and published Natron-2.3.16-beta3 Misc.ofx via MONDRIAN_OPENFX_INVERT_BINARY"]
fn third_party_invert_preserves_pixels_parameters_and_owner() {
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY")
            .expect("published OpenFX-Misc binary is required"),
    );
    assert!(binary.is_absolute() && binary.is_file());
    let inspection = inspect_openfx_binary(product_executable(), &binary)
        .expect("discover the external bundle in the supervised Product");
    let selected = inspection
        .plugins
        .iter()
        .filter(|plugin| plugin.identifier == IDENTIFIER)
        .collect::<Vec<_>>();
    assert_eq!(selected.len(), 1, "one exact published Invert class");
    assert_eq!(selected[0].api_version, 1);
    assert_eq!(
        (selected[0].version_major, selected[0].version_minor),
        (2, 0)
    );
    let description = describe_openfx_filter(product_executable(), &inspection, IDENTIFIER)
        .expect("admit the actual external Filter descriptor");
    assert_eq!(description.identifier, IDENTIFIER);
    assert_eq!(description.label, "InvertOFX");

    // The published CI enables OFX_EXTENSIONS_NATRON. These are its actual
    // IDs instead of the fallback processR/G/B/A names. The optional
    // `mask` control is absent for the Mondrian host.
    let defaults = [
        (RED, OpenFxParameterValue::Boolean(true), false, true),
        (GREEN, OpenFxParameterValue::Boolean(true), false, true),
        (BLUE, OpenFxParameterValue::Boolean(true), false, true),
        (ALPHA, OpenFxParameterValue::Boolean(true), false, true),
        ("premult", OpenFxParameterValue::Boolean(false), false, true),
        (
            "premultChannel",
            OpenFxParameterValue::Choice(3),
            true,
            true,
        ),
        (
            "maskInvert",
            OpenFxParameterValue::Boolean(false),
            false,
            true,
        ),
        ("mix", OpenFxParameterValue::Double(1.0), false, true),
        (
            "premultChanged",
            OpenFxParameterValue::Boolean(false),
            true,
            false,
        ),
    ];
    assert_eq!(description.parameters.len(), defaults.len());
    for (actual, (name, value, secret, enabled)) in description.parameters.iter().zip(defaults) {
        assert_eq!(actual.name, name);
        assert_eq!(actual.default_value, value, "{name} default");
        assert_eq!(
            (actual.secret, actual.enabled),
            (secret, enabled),
            "{name} flags"
        );
    }
    assert_eq!(
        description.parameters.iter().filter(|p| !p.secret && p.enabled).count(),
        7
    );
    assert_eq!(
        description.parameters.iter().filter(|p| p.secret).count(),
        2
    );
    let channel = &description.parameters[5];
    assert_eq!(
        channel
            .choices
            .iter()
            .map(|choice| (choice.key.as_str(), choice.label.as_str()))
            .collect::<Vec<_>>(),
        [("0", "R"), ("1", "G"), ("2", "B"), ("3", "A")]
    );
    assert!(channel.choices.iter().all(|choice| choice.display_rank.is_none()));
    let mix = &description.parameters[7];
    assert_eq!(mix.double_type, Some(OpenFxDoubleType::Plain));
    assert_eq!(mix.numeric_channels.len(), 1);
    assert_eq!(
        (
            mix.numeric_channels[0].minimum,
            mix.numeric_channels[0].maximum
        ),
        (0.0, 1.0)
    );
    assert_eq!(
        (
            mix.numeric_channels[0].display_minimum,
            mix.numeric_channels[0].display_maximum
        ),
        (0.0, 1.0)
    );
    assert!(!description.parameters[8].can_animate);

    let input = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(3, 2),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        INPUT.to_vec(),
    )
    .expect("nonuniform dyadic Straight Float input");
    let original = input.clone();
    let parameters = invert_rgb_parameters();
    let mut red_unchanged = parameters.clone();
    red_unchanged.insert(
        RED.to_owned(),
        OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false)),
    );
    let timing = OpenFxRenderTiming {
        frame: 0.0,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 12.0,
    };
    let cancellation = mondrian_core::ExecutionCancellationToken::new();
    let mut session = OpenFxFilterSession::prepare(
        product_executable(),
        &inspection,
        IDENTIFIER,
        3,
        2,
        input.format(),
        mondrian_effects::EffectProjectGeometry::new(3, 2, SampleAspectRatio::SQUARE)
            .expect("explicit full-frame project geometry"),
        &mut checkpoint(&cancellation),
    )
    .expect("original external Filter owner");
    let pid = session.worker_process_id();
    let owner = session.processor_owner();
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut native_owner = None;
        for (index, (bindings, expected)) in [
            (&parameters, &INVERTED_BITS),
            (&red_unchanged, &RED_UNCHANGED_BITS),
            (&parameters, &INVERTED_BITS),
        ]
        .into_iter()
        .enumerate()
        {
            let output = session
                .render(&timing, bindings, &input, &mut checkpoint(&cancellation))
                .expect("real external inversion and warm control change");
            assert_eq!(output.extent(), EffectFrameExtent::new(3, 2));
            assert_eq!(output.format(), input.format());
            assert_eq!(output.sampling(), input.sampling());
            assert_eq!(output.pixels().len(), expected.len());
            for (pixel, (actual, expected)) in output.pixels().iter().zip(expected).enumerate() {
                assert_eq!(
                    actual.map(f32::to_bits),
                    *expected,
                    "phase {index}, pixel {pixel}"
                );
            }
            assert_eq!(input, original, "external processing cannot mutate Source");
            assert_eq!(session.worker_process_id(), pid);
            assert_eq!(session.processor_owner(), owner);
            let feedback = session.take_feedback().expect("actual accepted native invocation");
            assert_eq!(feedback.owner, owner);
            assert_eq!(feedback.snapshot.invocation(), index as u64 + 1);
            let actual = feedback.snapshot.native_owner();
            if let Some(previous) = native_owner {
                assert_eq!(
                    actual, previous,
                    "warm controls retain the original native instance"
                );
            }
            native_owner = Some(actual);
        }
        // Partition both axes and fetch out of raster order. The pixel oracle
        // above also catches a seam or phase error that a flat input could hide.
        let mut stitched = [[0; 4]; INPUT.len()];
        let width = input.width() as usize;
        let height = input.height() as usize;
        for bounds in [[1, 0, 3, 1], [0, 0, 1, 2], [1, 1, 3, 2]] {
            let output = session
                .produce_image_region(
                    &timing,
                    &parameters,
                    Some(&input),
                    input.sampling(),
                    bounds,
                    &mut checkpoint(&cancellation),
                )
                .expect("actual Invert regional output");
            assert_eq!(output.domain().pixel_region(), [0, 0, 3, 2]);
            assert_eq!(output.pixel_bounds(), bounds);
            let (region, [x, y]) = output.image().unwrap();
            let rw = (bounds[2] - bounds[0]) as usize;
            let rh = (bounds[3] - bounds[1]) as usize;
            assert_eq!(
                [x as usize, y as usize],
                [bounds[0] as usize, height - bounds[3] as usize]
            );
            assert_eq!(
                [region.width() as usize, region.height() as usize],
                [rw, rh]
            );
            assert_eq!(region.format(), input.format());
            assert_eq!(region.sampling(), input.sampling());
            for (j, row) in region.pixels().chunks_exact(rw).enumerate() {
                let offset = (y as usize + j) * width + x as usize;
                for (destination, pixel) in stitched[offset..offset + rw].iter_mut().zip(row) {
                    *destination = pixel.map(f32::to_bits);
                }
            }
            assert_eq!(session.worker_process_id(), pid);
            let feedback = session.take_feedback().expect("regional invocation completed");
            assert_eq!(feedback.owner, owner);
            assert_eq!(Some(feedback.snapshot.native_owner()), native_owner);
        }
        assert_eq!(stitched, INVERTED_BITS);
        assert_eq!(input, original);
    }));
    // Settle the original owner even on RED, preserving the primary assertion.
    let cleanup = session.shutdown();
    drop(session);
    if let Err(failure) = target {
        std::panic::resume_unwind(failure);
    }
    cleanup.expect("original external Filter bounded shutdown");
}

fn invert_rgb_parameters() -> BTreeMap<String, OpenFxParameterBinding> {
    constant_parameters([
        (RED.to_owned(), OpenFxParameterValue::Boolean(true)),
        (GREEN.to_owned(), OpenFxParameterValue::Boolean(true)),
        (BLUE.to_owned(), OpenFxParameterValue::Boolean(true)),
        (ALPHA.to_owned(), OpenFxParameterValue::Boolean(false)),
        ("premult".to_owned(), OpenFxParameterValue::Boolean(false)),
        ("mix".to_owned(), OpenFxParameterValue::Double(1.0)),
    ])
}

#[test]
#[ignore = "requires a normal Product and published Natron Misc.ofx; run serially for timing"]
fn third_party_invert_measures_large_regional_publication() {
    use std::time::Instant;

    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").unwrap());
    let inspection = inspect_openfx_binary(product_executable(), &binary).unwrap();
    let parameters = invert_rgb_parameters();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightFloat,
    );
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let timing = OpenFxRenderTiming {
        frame: 0.0,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 12.0,
    };
    let cancellation = mondrian_core::ExecutionCancellationToken::new();
    for (width, height) in [(1920, 1080), (3840, 2160)] {
        let (w, h) = (width as i32, height as i32);
        let input = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(width, height),
            format,
            sampling,
            (0..width * height)
                .map(|i| {
                    let (x, y) = (i % width, i / width);
                    INPUT[((3 * x + 5 * y + x / 8 + y / 7) % INPUT.len() as u32) as usize]
                })
                .collect(),
        )
        .unwrap();
        let mut session = OpenFxFilterSession::prepare(
            product_executable(),
            &inspection,
            IDENTIFIER,
            width,
            height,
            format,
            mondrian_effects::EffectProjectGeometry::new(width, height, SampleAspectRatio::SQUARE)
                .unwrap(),
            &mut checkpoint(&cancellation),
        )
        .unwrap();
        // Split at non-tile-aligned coordinates, and visit the four windows
        // out of raster order. The two comparison workloads are a single
        // partial request and complete coverage obtained via four requests.
        let (mx, my) = (w / 2 + 3, h / 2 - 5);
        let partition = [
            [mx, 0, w, my],
            [0, my, mx, h],
            [0, 0, mx, my],
            [mx, my, w, h],
        ];
        let modes: [&[Option<[i32; 4]>]; 3] =
            [&[None], &[Some(partition[0])], &partition.map(Some)];
        let mut receipts = [Vec::new(), Vec::new(), Vec::new()];
        let mut native_owner = None;
        let qualification = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // One warmup for each mode. Rotate order to reduce thermal and
            // cache bias. Sample source and output verification outside timing.
            for round in 0..10 {
                for offset in 0..modes.len() {
                    let mode = (round + offset) % modes.len();
                    let mut elapsed = std::time::Duration::ZERO;
                    let mut bytes = 0;
                    for &bounds in modes[mode] {
                        let start = Instant::now();
                        let output = if let Some(bounds) = bounds {
                            session.produce_image_region(
                                &timing,
                                &parameters,
                                Some(&input),
                                sampling,
                                bounds,
                                &mut checkpoint(&cancellation),
                            )
                        } else {
                            session.produce_image(
                                &timing,
                                &parameters,
                                Some(&input),
                                sampling,
                                &mut checkpoint(&cancellation),
                            )
                        };
                        elapsed += start.elapsed();
                        let output = output.unwrap();
                        assert_eq!(output.domain().pixel_region(), [0, 0, w, h]);
                        let [left, bottom, right, top] = bounds.unwrap_or([0, 0, w, h]);
                        assert_eq!(output.pixel_bounds(), [left, bottom, right, top]);
                        bytes += output.layout().pixel_bytes();
                        let (frame, origin) = output.image().unwrap();
                        assert_eq!(origin, [left, h - top]);
                        assert_eq!(
                            (frame.width(), frame.height()),
                            ((right - left) as u32, (top - bottom) as u32)
                        );
                        assert_eq!(frame.format(), format);
                        assert_eq!(frame.sampling(), sampling);
                        let span = (right - left) as usize;
                        for (row, pixels) in frame.pixels().chunks_exact(span).enumerate() {
                            let src = ((h - top) as usize + row) * width as usize + left as usize;
                            assert!(
                                pixels.iter().zip(&input.pixels()[src..src + span]).all(
                                    |(a, s)| {
                                        a.map(f32::to_bits)
                                            == [1.0 - s[0], 1.0 - s[1], 1.0 - s[2], s[3]]
                                                .map(f32::to_bits)
                                    }
                                ),
                                "mode {mode}, round {round}, bounds {bounds:?}, row {row}",
                            );
                        }
                        let owner = session.take_feedback().unwrap().snapshot.native_owner();
                        assert_eq!(owner, *native_owner.get_or_insert(owner));
                    }
                    let pixels = if mode == 1 {
                        let [l, b, r, t] = partition[0];
                        ((r - l) * (t - b)) as usize
                    } else {
                        (width * height) as usize
                    };
                    assert_eq!(bytes, pixels * std::mem::size_of::<[f32; 4]>());
                    if round != 0 {
                        receipts[mode].push(elapsed);
                    }
                }
            }
        }));
        let shutdown = session.shutdown();
        if let Err(failure) = qualification {
            std::panic::resume_unwind(failure);
        }
        shutdown.unwrap();

        for (name, samples) in ["full", "partial", "partition"].into_iter().zip(&mut receipts) {
            samples.sort_unstable();
            let (_, median, max) = (
                samples[0],
                samples[samples.len() / 2],
                samples[samples.len() - 1],
            );
            println!(
                "invert {width}x{height} {name}: n={} p50_ms={:.3} min_ms={:.3} max_ms={:.3}",
                samples.len(),
                median.as_secs_f64() * 1000.0,
                samples[0].as_secs_f64() * 1000.0,
                max.as_secs_f64() * 1000.0,
            );
        }
    }
}

#[test]
#[ignore = "requires current Product and published Natron-2.3.16-beta3 Misc.ofx via MONDRIAN_OPENFX_INVERT_BINARY"]
fn third_party_invert_authored_graph_preserves_boolean_pixels_and_owner() {
    use mondrian_effects::{
        EffectCachePolicy, EffectDeterminism, EffectExecutionSession, EffectExecutionSessionConfig,
        EffectGraphNodeKind, EffectProcessorControl, EffectProcessorExecutionOrigin,
        EffectProcessorRetention, EffectRenderOp,
    };

    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY")
            .expect("published OpenFX-Misc binary is required"),
    );
    assert!(binary.is_absolute() && binary.is_file());
    let inspection = inspect_openfx_binary(product_executable(), &binary)
        .expect("discover the external bundle in the supervised Product");
    let selected = inspection
        .plugins
        .iter()
        .find(|plugin| plugin.identifier == IDENTIFIER)
        .expect("published Invert class");
    assert_eq!(
        (
            selected.api_version,
            selected.version_major,
            selected.version_minor
        ),
        (1, 2, 0)
    );
    let description = describe_openfx_filter(product_executable(), &inspection, IDENTIFIER)
        .expect("actual external Filter descriptor");
    assert_eq!(description.parameters.len(), 9);
    let kind = register_selected_openfx_filter(product_executable(), &inspection, IDENTIFIER)
        .expect("register the actual external Filter through the original registry");
    assert_eq!(
        mondrian_effects::effect_definition(&kind)
            .expect("registered definition")
            .execution_contract()
            .determinism,
        EffectDeterminism::Nondeterministic,
    );
    let mut effect = instantiate_effect_node(kind).expect("one canonical authored occurrence");
    assert_eq!(effect.properties.iter().count(), 7);
    let mut parameter_ids = BTreeMap::new();
    let mut expected_bindings = BTreeMap::new();
    for parameter in &description.parameters {
        let hidden = matches!(parameter.name.as_str(), "premultChannel" | "premultChanged");
        assert_eq!(parameter.secret, hidden, "{} visibility", parameter.name);
        assert_eq!(parameter.enabled, parameter.name != "premultChanged");
        let properties = effect
            .properties
            .iter()
            .filter(|(_, property)| property.descriptor.display_name == parameter.label)
            .collect::<Vec<_>>();
        assert_eq!(
            properties.len(),
            usize::from(!hidden),
            "{} author projection",
            parameter.name
        );
        if !hidden {
            parameter_ids.insert(
                parameter.name.as_str(),
                properties[0].1.descriptor.parameter_id().clone(),
            );
        }
        expected_bindings.insert(
            parameter.name.clone(),
            OpenFxParameterBinding::constant(parameter.default_value.clone()),
        );
    }
    assert_eq!(
        parameter_ids.keys().copied().collect::<Vec<_>>(),
        [ALPHA, BLUE, GREEN, RED, "maskInvert", "mix", "premult"]
    );
    for name in [RED, ALPHA] {
        effect
            .set_static_value_by_parameter(
                parameter_ids.get(name).expect("canonical Boolean ID"),
                PropertyValue::Bool(false),
            )
            .expect("author a static Boolean through the original parameter contract");
        expected_bindings.insert(
            name.to_owned(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false)),
        );
    }
    assert_eq!(
        expected_bindings["premultChannel"],
        OpenFxParameterBinding::constant(OpenFxParameterValue::Choice(3))
    );
    assert_eq!(
        expected_bindings["premultChanged"],
        OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false))
    );
    let original_effect = effect.clone();
    let geometry = mondrian_effects::EffectProjectGeometry::new(3, 2, SampleAspectRatio::SQUARE)
        .expect("explicit full-frame owner geometry");
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        std::slice::from_ref(&effect),
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        EffectFrameContext::new(
            Rational::FPS_24,
            geometry,
            TimelineTimeRange::new(
                TimelineTime::ZERO,
                TimelineTime::new(13, 24).expect("source end"),
            )
            .expect("source range"),
        )
        .expect("canonical owner frame context"),
        &LutPreparationCache::uncached(),
    )
    .expect("prepare the actual external Filter as an authored Effects program");
    let input = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(3, 2),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        INPUT.to_vec(),
    )
    .expect("original nonuniform dyadic source");
    let original_input = input.clone();
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: 64 * 1024 * 1024,
        max_working_bytes: 128 * 1024 * 1024,
        max_cache_entries: 0,
        max_cache_bytes: 0,
        max_gpu_plan_entries: 0,
        max_gpu_plan_bytes: 0,
    });
    session.bind_generation(1);
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut native_identity = None;
        for frame in 0..3_i64 {
            let graph = program
                .evaluate(TimelineTime::new(frame, 24).expect("exact authored time"))
                .expect("evaluate the original prepared program");
            let native_nodes = graph
                .graph()
                .nodes
                .iter()
                .filter_map(|node| match &node.kind {
                    EffectGraphNodeKind::UnaryEffect {
                        op: EffectRenderOp::Custom { params, cache_policy, .. },
                        ..
                    } => Some((params, cache_policy)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(native_nodes.len(), 1);
            let (params, cache_policy) = native_nodes[0];
            assert_eq!(*cache_policy, EffectCachePolicy::Uncacheable);
            let bindings: BTreeMap<String, OpenFxParameterBinding> =
                serde_json::from_value(params["values"].clone())
                    .expect("actual canonical native bindings");
            assert_eq!(
                bindings, expected_bindings,
                "all nine bindings, including hidden defaults"
            );
            let timing: OpenFxRenderTiming = serde_json::from_value(params["timing"].clone())
                .expect("actual canonical native timing");
            assert_eq!(
                timing,
                OpenFxRenderTiming {
                    frame: frame as f64,
                    frame_rate: 24.0,
                    first_frame: 0.0,
                    last_frame: 12.0
                }
            );
            let mut control = EffectProcessorControl::uncancelled();
            let output = session
                .apply_compiled_rgba_f32(input.view(), &graph, frame, &mut control)
                .expect("run the real external Invert through the canonical graph");
            assert_eq!(output.extent(), input.extent());
            assert_eq!(output.format(), input.format());
            assert_eq!(output.sampling(), input.sampling());
            assert_eq!(output.pixels().len(), RED_UNCHANGED_BITS.len());
            for (pixel, (actual, expected)) in
                output.pixels().iter().zip(RED_UNCHANGED_BITS).enumerate()
            {
                assert_eq!(
                    actual.map(f32::to_bits),
                    expected,
                    "frame {frame}, pixel {pixel}"
                );
            }
            assert_eq!(
                input, original_input,
                "canonical execution cannot mutate Source"
            );
            assert_eq!(
                effect, original_effect,
                "execution cannot mutate author state"
            );
            let receipts = control.take_feedback().expect("actual canonical invocation receipts");
            assert_eq!(receipts.len(), 1);
            let receipt = receipts.iter().next().expect("one real external processor invocation");
            assert_eq!(receipt.occurrence_id(), effect.id.into());
            assert_eq!(receipt.preparation.occurrence_id, effect.id.into());
            assert_eq!(receipt.preparation.project_geometry, Some(geometry));
            assert_eq!(
                (receipt.preparation.width, receipt.preparation.height),
                (3, 2)
            );
            assert_eq!(receipt.preparation.format, input.format());
            assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
            assert!(matches!(
                receipt.feedback.origin,
                EffectProcessorExecutionOrigin::SupervisedChild { .. }
            ));
            assert_eq!(receipt.feedback.snapshot.invocation(), frame as u64 + 1);
            let identity = (
                receipt.preparation,
                receipt.provider_revision,
                receipt.feedback.owner,
                receipt.feedback.origin,
                receipt.feedback.snapshot.native_owner(),
            );
            if let Some(previous) = &native_identity {
                assert_eq!(
                    &identity, previous,
                    "one original supervisor/PID/native owner across frames"
                );
            } else {
                native_identity = Some(identity);
            }
            assert_eq!(session.diagnostics().processor_instances, 1);
            assert_eq!(session.diagnostics().cache_entries, 0);
        }
    }));
    // This existing void API retires the original bank and drops its native
    // owner. It cannot report or qualify the direct gate's 100ms graceful close.
    session.retire_processor_resources();
    let remaining_processors = session.diagnostics().processor_instances;
    drop(session);
    if let Err(failure) = target {
        std::panic::resume_unwind(failure);
    }
    assert_eq!(remaining_processors, 0);
}

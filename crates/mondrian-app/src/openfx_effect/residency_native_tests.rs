//! Published plug-in ownership under the normal Effects residency policy.
use super::*;
use mondrian_core::{ColorFrameAlpha, ImageSampling, Rational, TimelineTime, WorkingColorSpace};
use mondrian_effects::{
    instantiate_effect_node_with_project_geometry, EffectColorDomain, EffectExecutionSession,
    EffectExecutionSessionConfig, EffectFrameContext, EffectFrameExtent, EffectProcessorRetention,
    EffectProjectGeometry, EffectValueFormat, EffectWorkingPrecision, LutPreparationCache,
    PreparedEffectProgram,
};

fn published_constant_renderer(
) -> impl Fn(&mut EffectExecutionSession, usize) -> crate::openfx_host::OpenFxNativeFrameIdentity {
    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
    const CONSTANT: &str = "net.sf.openfx.ConstantPlugin";
    let kind = register_selected_openfx_generator(&product, &inspection, CONSTANT).unwrap();
    let description =
        crate::openfx_host::describe_openfx_generator(&product, &inspection, CONSTANT).unwrap();
    let color = description
        .parameters
        .iter()
        .find(|p| {
            !p.secret && p.enabled && matches!(p.default_value, OpenFxParameterValue::Rgba(_))
        })
        .expect("the published Constant RGBA control");
    let identity = format!("{CONSTANT}\0{}", color.name);
    let parameter =
        mondrian_core::ParameterId::new(stable_key("openfx.param.", identity.as_bytes())).unwrap();
    let extent = EffectFrameExtent::new(2, 1);
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::PremultipliedFloat,
    );
    let geometry =
        EffectProjectGeometry::new(2, 1, mondrian_core::SampleAspectRatio::SQUARE).unwrap();
    let context = EffectFrameContext::new(
        Rational::FPS_24,
        geometry,
        mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
    )
    .unwrap();
    let prepare = |rgba| {
        let mut node =
            instantiate_effect_node_with_project_geometry(kind.clone(), geometry).unwrap();
        node.set_static_value_by_parameter(
            &parameter,
            mondrian_core::automation::PropertyValue::DoubleColor(rgba),
        )
        .unwrap();
        PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            &[node],
            &[],
            &[],
            &[],
            WorkingColorSpace::LinearRec709,
            context,
            &LutPreparationCache::uncached(),
        )
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap()
    };
    let colors = [[0.125, 0.25, 0.75, 1.0], [0.75, 0.5, 0.25, 1.0]];
    let graphs = colors.map(prepare);
    move |bank: &mut EffectExecutionSession, which: usize| {
        let mut control = EffectProcessorControl::uncancelled();
        let frame = bank
            .generate_compiled_rgba_f32(
                extent,
                format,
                ImageSampling::UNIT_SQUARE,
                &graphs[which],
                0,
                &mut control,
            )
            .unwrap();
        assert_eq!(
            frame.pixels(),
            &[colors[which].map(|value| value as f32); 2]
        );
        let feedback = control.take_feedback().expect("actual native receipt");
        assert_eq!(feedback.len(), 1);
        let receipt = feedback.iter().next().unwrap();
        assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
        crate::openfx_host::OpenFxNativeFrameIdentity::from_feedback(&receipt.feedback)
            .expect("the pixels came from a supervised native child")
    }
}

#[test]
#[ignore = "requires same-source normal Product and published Natron Misc.ofx"]
fn published_constant_residency_evicts_under_slot_and_byte_limits() {
    let render = published_constant_renderer();
    let defaults = EffectExecutionSessionConfig::default();
    // Exercise each bound independently. The byte limit is the measured cost
    // of one live resident at this geometry.
    for max_processor_instances in [1, 2] {
        let mut config = EffectExecutionSessionConfig {
            max_processor_instances,
            max_processor_bytes: defaults.max_processor_bytes,
            ..EffectExecutionSessionConfig::uncached(defaults.max_working_bytes)
        };
        let mut bank = EffectExecutionSession::new(config);
        let original = render(&mut bank, 0);
        let mut previous = original;
        let diagnostics = bank.diagnostics();
        let retained_bytes = diagnostics.processor_bytes;
        assert_eq!(diagnostics.processor_instances, 1, "{diagnostics:?}");
        assert!(
            retained_bytes > 0 && retained_bytes <= config.max_processor_bytes / 2,
            "the unconstrained byte budget must admit two owners, diagnostics={diagnostics:?}",
        );
        if max_processor_instances == 2 {
            config.max_processor_bytes = retained_bytes;
            bank.reconfigure(config);
        }

        for (previous_graph, graph) in [(0, 0), (0, 1), (1, 1), (1, 0), (0, 0)] {
            let current = render(&mut bank, graph);
            if graph == previous_graph {
                assert!(current.same_instance(previous));
            } else {
                assert_ne!(current.processor_owner(), previous.processor_owner());
                assert_ne!(current.processor_owner(), original.processor_owner());
            }
            previous = current;
            assert_eq!(bank.diagnostics().processor_instances, 1);
            assert_eq!(bank.diagnostics().processor_bytes, retained_bytes);
        }

        if max_processor_instances == 2 {
            config.max_processor_bytes = retained_bytes - 1;
            bank.reconfigure(config);
        } else {
            bank.retire_processor_resources();
        }
        let empty = bank.diagnostics();
        assert_eq!((empty.processor_instances, empty.processor_bytes), (0, 0));
    }
}

#[test]
#[ignore = "measures a supervised 64-second process-tree run with published Natron Misc.ofx"]
fn published_constant_residency_measures_process_memory() {
    use mondrian_platform::{ProcessMemoryProbe, ProcessMemoryScope, SystemPlatformService};
    use std::time::{Duration, Instant};

    const CYCLES: usize = 8;
    const WARM_WINDOW: Duration = Duration::from_secs(8);
    const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
    let render = published_constant_renderer();
    let defaults = EffectExecutionSessionConfig::default();
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        max_processor_bytes: defaults.max_processor_bytes,
        ..EffectExecutionSessionConfig::uncached(defaults.max_working_bytes)
    });

    let sample = || {
        let result = SystemPlatformService.product_process_tree_memory();
        assert!(
            result.is_complete_for(ProcessMemoryScope::ProductProcessTree),
            "{result:?}"
        );
        result
    };
    let baseline = sample();
    assert_eq!(baseline.observed_process_count, 1);
    let mut warm_process_count = None;
    let mut warm = Vec::new();
    let mut retired = Vec::new();
    let mut owner = None;
    let mut frames = 0;
    for cycle in 0..CYCLES {
        let graph = cycle % 2;
        let current = render(&mut bank, graph);
        if let Some(previous) = owner {
            assert_ne!(current.processor_owner(), previous);
        }
        owner = Some(current.processor_owner());
        frames += 1;

        // Leave one real owner live throughout each warm window. Observe the
        // product tree between renders, outside the isolated worker.
        let end = Instant::now() + WARM_WINDOW;
        let mut next_sample = Instant::now();
        while Instant::now() < end {
            assert!(render(&mut bank, graph).same_instance(current));
            frames += 1;
            let now = Instant::now();
            if now >= next_sample {
                let observed = sample();
                // Windows can attach a console host to the native worker.
                // Its memory and lifetime are part of the observed tree.
                assert!(observed.observed_process_count > baseline.observed_process_count);
                assert_eq!(
                    observed.observed_process_count,
                    *warm_process_count.get_or_insert(observed.observed_process_count),
                    "process tree changed while a single native owner was retained",
                );
                warm.push(observed);
                next_sample = now + SAMPLE_INTERVAL;
            }
        }
        bank.retire_processor_resources();
        assert_eq!(bank.diagnostics().processor_instances, 0);
        let observed = sample();
        assert_eq!(
            observed.observed_process_count,
            baseline.observed_process_count
        );
        retired.push(observed);
    }
    assert!(
        warm.len() >= CYCLES * 2,
        "insufficient observations across the warm windows"
    );
    let summarize = |samples: &[mondrian_platform::ProcessMemoryProbeResult]| {
        let spread = |values: Vec<u64>| {
            serde_json::json!({
                "first": values.first(),
                "last": values.last(),
                "min": values.iter().min(),
                "max": values.iter().max(),
            })
        };
        serde_json::json!({
            "samples": samples.len(),
            "resident_bytes": spread(samples.iter().map(|s| s.resident_bytes.unwrap()).collect()),
            "private_bytes": spread(samples.iter().map(|s| s.private_memory_bytes.unwrap()).collect()),
        })
    };
    println!(
        "MONDRIAN_OPENFX_MEMORY={}",
        serde_json::json!({
            "backend": baseline.backend,
            "private_metric": baseline.private_memory_metric,
            "cycles": CYCLES,
        "warm_process_count": warm_process_count,
            "successful_frames": frames,
            "warm": summarize(&warm),
            "retired": summarize(&retired),
            "baseline": summarize(&[baseline]),
        })
    );
}

#[test]
#[ignore = "requires rebuilt standard Product and official SDK headers for BytesDefaultProbe"]
fn bytes_static_value_reaches_native_filter_from_the_compiled_effect_graph() {
    const TEST: &str = "openfx_effect::residency_native_tests::bytes_static_value_reaches_native_filter_from_the_compiled_effect_graph";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_DEFAULT_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
    const PLUGIN: &str = "org.mondrian.fixture.bytes-default-a";
    let kind = register_selected_openfx_filter(&product, &inspection, PLUGIN).unwrap();
    let geometry =
        EffectProjectGeometry::new(1, 1, mondrian_core::SampleAspectRatio::SQUARE).unwrap();
    let mut node = instantiate_effect_node_with_project_geometry(kind, geometry).unwrap();
    let id = ParameterId::new(stable_key(
        "openfx.param.",
        b"org.mondrian.fixture.bytes-default-a\0payload",
    ))
    .unwrap();
    let extent = EffectFrameExtent::new(1, 1);
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::PremultipliedFloat,
    );
    let source = mondrian_effects::EffectFloatFrame::from_pixels(
        extent,
        format,
        ImageSampling::UNIT_SQUARE,
        vec![[0.0, 0.0, 0.0, 1.0]],
    )
    .unwrap();
    let context = EffectFrameContext::new(
        Rational::FPS_24,
        geometry,
        mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
    )
    .unwrap();
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig::default());
    let mut owner = None;
    // A same-size edit updates the same occurrence's live instance. The
    // probe records its Create value and counts each Bytes change action.
    let initial = 9_u8;
    for (value, changes) in [(initial, 0_u8), (11, 1)] {
        let authored = mondrian_core::ParameterBytes::new(vec![value; 10 * 1024 * 1024]).unwrap();
        node.set_static_value_by_parameter(&id, PropertyValue::Bytes(authored)).unwrap();
        let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            std::slice::from_ref(&node),
            &[],
            &[],
            &[],
            WorkingColorSpace::LinearRec709,
            context,
            &LutPreparationCache::uncached(),
        )
        .unwrap();
        for index in [0, 1] {
            let graph = program.evaluate(TimelineTime::new(index, 24).unwrap()).unwrap();
            let mut control = EffectProcessorControl::uncancelled();
            let result = bank
                .apply_compiled_rgba_f32(source.view(), &graph, index, &mut control)
                .unwrap();
            let startup_and_changes = f32::from(initial) + f32::from(changes) / 256.0;
            assert_eq!(
                result.pixels(),
                &[[f32::from(value), 0.0, startup_and_changes, 1.0]]
            );
            let feedback = control.take_feedback().unwrap();
            let actual = crate::openfx_host::OpenFxNativeFrameIdentity::from_feedback(
                &feedback.iter().next().unwrap().feedback,
            )
            .unwrap();
            assert!(actual.same_instance(*owner.get_or_insert(actual)));
        }
    }
}

#[test]
#[ignore = "requires rebuilt Product and the BytesCurveProbe bundle"]
fn bytes_curves_reuse_the_minimum_working_set_and_refuse_oversized_replacement() {
    use crate::app::execution_resource_coordination::{
        ExecutionResourceCoordinator, MachineResourceClass, MachineResourceProfile,
    };
    use mondrian_core::automation::{InterpolationType, Keyframe};
    use mondrian_effects::{EffectExecutionError, EffectFloatExecutionError};

    const TEST: &str = concat!(
        "openfx_effect::residency_native_tests::",
        "bytes_curves_reuse_the_minimum_working_set_and_refuse_oversized_replacement",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let profile = MachineResourceProfile::from_capacity(Some(8 * 1024 * 1024 * 1024), 4);
    assert_eq!(profile.class, MachineResourceClass::MinimumSupported);
    let policy = ExecutionResourceCoordinator::new(profile).decision();
    let budget = policy.preview.effect_cache;
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: budget.max_processor_instances,
        max_processor_bytes: budget.max_processor_bytes,
        ..EffectExecutionSessionConfig::uncached(budget.max_working_bytes)
    });
    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_CURVE_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
    let plugin = "org.mondrian.fixture.bytes-curve";
    let kind = register_selected_openfx_filter(&product, &inspection, plugin).unwrap();
    let geometry =
        EffectProjectGeometry::new(1, 1, mondrian_core::SampleAspectRatio::SQUARE).unwrap();
    let mut effect = instantiate_effect_node_with_project_geometry(kind, geometry).unwrap();
    let parameter = ParameterId::new(stable_key(
        "openfx.param.",
        b"org.mondrian.fixture.bytes-curve\0payload",
    ))
    .unwrap();
    let path = effect
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &parameter)
        .map(|(path, _)| path.to_owned())
        .expect("registered Bytes curve parameter");
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::PremultipliedFloat,
    );
    let source = mondrian_effects::EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(1, 1),
        format,
        ImageSampling::UNIT_SQUARE,
        vec![[0.0, 0.0, 0.0, 1.0]],
    )
    .unwrap();
    let grid = Rational::FPS_23976;
    let at_frame = |frame| TimelineTime::new(frame * grid.den, grid.num).unwrap();
    let context = EffectFrameContext::new(
        grid,
        geometry,
        mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, at_frame(10)).unwrap(),
    )
    .unwrap();
    let author_time = TimelineTime::new(17 * grid.den, 2 * grid.num).unwrap();
    let key = |frame, bytes| {
        Keyframe::from_preset(
            at_frame(frame),
            PropertyValue::Bytes(mondrian_core::ParameterBytes::new(bytes).unwrap()),
            InterpolationType::Hold,
        )
    };
    effect.properties.set_keyframe(&path, key(0, vec![13])).unwrap();
    effect.properties.set_keyframe(&path, key(2, vec![])).unwrap();
    // The graph retains its stable occurrence across author updates.
    let prepare = |node: &mondrian_core::effect_data::EffectNode| {
        PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            std::slice::from_ref(node),
            &[],
            &[],
            &[],
            WorkingColorSpace::LinearRec709,
            context,
            &LutPreparationCache::uncached(),
        )
        .unwrap()
        .evaluate(author_time)
        .unwrap()
    };
    let render = |bank: &mut EffectExecutionSession, graph, rgb: [f32; 3]| {
        let mut control = EffectProcessorControl::uncancelled();
        let output = bank.apply_compiled_rgba_f32(source.view(), graph, 8, &mut control).unwrap();
        assert_eq!(output.pixels(), &[[rgb[0], rgb[1], rgb[2], 1.0]]);
        let feedback = control.take_feedback().unwrap();
        let receipt = feedback.iter().next().unwrap();
        assert_eq!(receipt.retention, EffectProcessorRetention::Retained);
        crate::openfx_host::OpenFxNativeFrameIdentity::from_feedback(&receipt.feedback).unwrap()
    };
    effect.properties.set_keyframe(&path, key(9, vec![27])).unwrap();
    let small = prepare(&effect);
    let origin = render(&mut bank, &small, [0.0, 0.0, 27.0]);
    let small_resident = bank.diagnostics().processor_bytes;

    let medium = mondrian_core::MAX_PARAMETER_BYTES / 8;
    effect.properties.set_keyframe(&path, key(9, vec![31; medium])).unwrap();
    let warm = prepare(&effect);
    let updated = render(&mut bank, &warm, [0.0, 0.0, 31.0]);
    assert!(updated.same_instance(origin));
    let warm_resident = bank.diagnostics().processor_bytes;
    assert_eq!(warm_resident - small_resident, medium - 1);
    assert!(render(&mut bank, &warm, [0.0, 0.0, 31.0]).same_instance(origin));
    assert_eq!(bank.diagnostics().processor_bytes, warm_resident);

    let oversized = 3 * mondrian_core::MAX_PARAMETER_BYTES / 4;
    effect.properties.set_keyframe(&path, key(9, vec![37; oversized])).unwrap();
    let excessive = prepare(&effect);
    let mut control = EffectProcessorControl::uncancelled();
    let refused = bank.apply_compiled_rgba_f32(source.view(), &excessive, 8, &mut control);
    assert!(
        matches!(refused, Err(EffectFloatExecutionError::CustomProcessor(EffectExecutionError::ProcessorHostResourceRefused { ref receipt, .. }))
            if receipt.retention == EffectProcessorRetention::Retained),
        "{refused:?}"
    );
    assert_eq!(bank.diagnostics().processor_bytes, warm_resident);
    assert!(render(&mut bank, &warm, [0.0, 0.0, 31.0]).same_instance(origin));

    effect.properties.clear_animation(&path, author_time).unwrap();
    let static_empty = prepare(&effect);
    assert!(render(&mut bank, &static_empty, [0.0; 3]).same_instance(origin));
    assert!(bank.diagnostics().processor_bytes < small_resident);
}

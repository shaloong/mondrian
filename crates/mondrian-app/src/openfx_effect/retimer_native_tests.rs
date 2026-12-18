//! Actual Product worker and original graph/input service, with a procedural source.
use super::*;
use mondrian_core::automation::{InterpolationType, Keyframe, PropertyMutation};
use mondrian_core::{
    ImageSampling, Rational, SampleAspectRatio, TimelineTime, TimelineTimeRange, WorkingColorSpace,
};
use mondrian_effects::*;

const RATE: i64 = 16;
const GENERATION: u64 = 19;
fn sampling() -> ImageSampling {
    ImageSampling::new(SampleAspectRatio::SQUARE, [Rational::new(1, 1); 2]).unwrap()
}
fn pixels(frame: f64, x: u32, y: u32) -> [f32; 4] {
    let base = (frame * frame / 128.0 + frame / 64.0) as f32;
    let index = (3 * y + x) as f32;
    [
        base + index / 16.0,
        -2.0 * base - index / 32.0,
        4.0 + base + index / 8.0,
        0.25 + index / 32.0,
    ]
}
fn source_format() -> EffectValueFormat {
    // PreparedTemporalFrameSet is the existing straight-coverage executor.
    // HDR RGB is retained; native Float alpha is a separate representation.
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightCoverage,
    )
}
fn image(frame: f64) -> EffectFloatFrame {
    EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(3, 2),
        source_format(),
        sampling(),
        (0..2).flat_map(|y| (0..3).map(move |x| pixels(frame, x, y))).collect(),
    )
    .unwrap()
}
struct Source<'a> {
    program: &'a PreparedEffectProgram,
    requests: Vec<TimelineTime>,
}
impl EffectProcessorInputService for Source<'_> {
    fn prepare_input(
        &mut self,
        stage: &CompiledEffectStageBinding,
        input: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        assert_eq!(stage.stage_index(), 0, "original source before the Retimer");
        self.requests.push(input.time);
        let extent = EffectFrameExtent::new(3, 2);
        assert_eq!(input.frame_extent, extent);
        assert_eq!(input.sampling, sampling());
        assert_eq!(
            input.format,
            source_format(),
            "same original temporal source contract"
        );
        let origin = [0, 0];
        let roi = input.region.pixel_roi(extent, origin)?;
        let request = EffectTemporalExecutionRequest::new(
            GENERATION,
            EffectExecutionContinuity::Continuous,
            input.time,
            extent,
            input.sampling,
            roi,
            mondrian_core::ExecutionCancellationToken::default().with_deadline(input.deadline),
        );
        let execution = self
            .program
            .input_for_stage(stage)
            .unwrap()
            .prepare_execution(&request, |_| Ok(0))?;
        admit(execution.demands().coverage_bytes())?;
        let mut identity = Sha256::new();
        identity
            .update(b"retimer-input/source/quadratic-f32-linear709-straight-coverage/3x2/16fps/v1");
        identity.update(input.time.numerator().to_le_bytes());
        identity.update(input.time.denominator().to_le_bytes());
        let identity = EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(
            identity.finalize().into(),
        );
        let mut tiles = Vec::new();
        for demand in execution.demands().requests() {
            let roi = demand.input_roi().region();
            let frame = input.time.to_f64() * RATE as f64;
            let values = (roi.y()..roi.y() + roi.height())
                .flat_map(|y| (roi.x()..roi.x() + roi.width()).map(move |x| pixels(frame, x, y)))
                .collect();
            tiles.push((
                *demand,
                EffectFrameTileF32::new(input.time, extent, input.sampling, roi, 0, values)
                    .unwrap(),
            ));
        }
        let frames =
            PreparedTemporalFrameSet::prepare(identity, execution.demands().clone(), tiles)
                .unwrap();
        Ok(PreparedEffectProcessorInput::temporal(
            execution, frames, origin,
        ))
    }
}

#[test]
#[ignore = "requires RetimerProbe/current normal Product; original graph source and host author mapping"]
fn retimer_host_mapping_uses_original_graph_and_retained_owner() {
    const TEST:&str="openfx_effect::retimer_native_tests::retimer_host_mapping_uses_original_graph_and_retained_owner";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    qualify_retimer(
        "MONDRIAN_OPENFX_RETIMER_PROBE_BINARY",
        "org.mondrian.fixture.retimer",
    );
}

#[test]
#[ignore = "requires unmodified official SDK Retimer and current normal Product"]
fn official_retimer_host_mapping_uses_original_graph_and_retained_owner() {
    const TEST:&str="openfx_effect::retimer_native_tests::official_retimer_host_mapping_uses_original_graph_and_retained_owner";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    qualify_retimer(
        "MONDRIAN_OPENFX_RETIMER_REFERENCE_BINARY",
        "net.sf.openfx.retimer",
    );
}

fn qualify_retimer(binary_variable: &str, identifier: &str) {
    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("normal Product"));
    let binary = PathBuf::from(std::env::var_os(binary_variable).expect("selected Retimer binary"));
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin(identifier).unwrap();
    let kind =
        register_selected_openfx_version(&helper, &inspection, plugin, OpenFxContext::Retimer)
            .unwrap();
    let mut effect = instantiate_effect_node(kind).unwrap();
    let native_id = effect.id;
    let mode = ParameterId::new(retimer::MODE_ID).unwrap();
    let source_frame = ParameterId::new(retimer::FRAME_ID).unwrap();
    let geometry = EffectProjectGeometry::new(3, 2, SampleAspectRatio::SQUARE).unwrap();
    let context = EffectFrameContext::new(
        Rational::new(RATE, 1),
        geometry,
        TimelineTimeRange::new(
            TimelineTime::new(-8, RATE).unwrap(),
            TimelineTime::new(32, RATE).unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    let prepare = |effect: &mondrian_effects::EffectNode| {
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
    let identity_program = prepare(&effect);
    let factory = OpenFxProcessorFactory {
        helper,
        inspection: inspection.clone(),
        plugin: plugin.clone(),
        context: OpenFxContext::Retimer,
        frame_order: OpenFxFrameOrder::Independent,
        instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
        backend: OpenFxRenderBackend::Cpu,
        parameter_bytes_support: OpenFxBytesSupport::Disabled,
        current_source_only: false,
        input_layout: crate::openfx_host::OpenFxInputLayout::for_context(OpenFxContext::Retimer)
            .unwrap(),
    };
    assert_eq!(
        factory.input_role(),
        EffectFloatProcessorInputRole::SingleImage
    );
    let storage = factory
        .storage(EffectFloatProcessorSizing {
            occurrence_id: native_id.into(),
            parallelism: std::num::NonZeroUsize::MIN,
            width: 3,
            height: 2,
            alpha_formats: mondrian_core::ColorFrameAlphaFormats::only(source_format().alpha()),
        })
        .unwrap();
    let working = 8 * storage.active_peak_bytes()
        + 8 * factory.feedback_budget_bytes()
        + 256 * 1024
        + EFFECT_PROCESSOR_FEEDBACK_SLOTS * std::mem::size_of::<EffectProcessorFeedbackReceipt>();
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 1,
        // The live owner can retain Suite memory beyond the static estimate.
        max_processor_bytes: working,
        ..EffectExecutionSessionConfig::uncached(working)
    });
    bank.bind_generation(GENERATION);
    let mut owner = None;
    let cases: [(&str, i64, f64); 8] = [
        ("identity", 13, 3.25),
        ("identity", -5, -1.25),
        ("zero", 29, 0.0),
        ("custom", -9, 9.5),
        ("curve", 9, 5.5),
        ("curve", 1, 1.5),
        ("captured", 21, 5.25),
        ("zero", 29, 0.0),
    ];
    for (index, (mode_name, quarter, mapped)) in cases.into_iter().enumerate() {
        let mode_value = if mode_name == "identity" {
            "identity"
        } else {
            "custom"
        };
        effect
            .set_static_value_by_parameter(&mode, PropertyValue::Enum(mode_value.into()))
            .unwrap();
        let mut property = effect.properties.property(retimer::FRAME_ID).unwrap().clone();
        property.set_animation_enabled(mode_name == "curve");
        effect.properties.upsert(property);
        if mode_name == "curve" {
            for (time, value) in [
                (TimelineTime::ZERO, 1.0),
                (TimelineTime::new(4, RATE).unwrap(), 9.0),
            ] {
                effect
                    .properties
                    .apply_mutation(PropertyMutation::SetKeyframe {
                        path: retimer::FRAME_ID.into(),
                        keyframe: Keyframe::from_preset(
                            time,
                            PropertyValue::Double(value),
                            InterpolationType::Linear,
                        ),
                    })
                    .unwrap();
            }
        } else {
            effect
                .set_static_value_by_parameter(
                    &source_frame,
                    PropertyValue::Double(if mode_name == "custom" { 9.5 } else { 0.0 }),
                )
                .unwrap();
        }
        let author = serde_json::to_value(&effect).unwrap();
        let restored: mondrian_effects::EffectNode =
            serde_json::from_value(author.clone()).unwrap();
        let custom_program = prepare(&restored);
        let program = if mode_name == "captured" {
            &identity_program
        } else {
            &custom_program
        };
        let time = TimelineTime::new(quarter, 4 * RATE).unwrap();
        let graph = program.evaluate(time).unwrap();
        let current = image(quarter as f64 / 4.0);
        let mut source = Source { program, requests: Vec::new() };
        let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
        let output = bank.apply_compiled_rgba_f32(current.view(), &graph, 0, &mut control).unwrap();
        let floor = mapped.floor();
        let blend = (mapped - floor) as f32;
        for (pixel, actual) in output.pixels().iter().enumerate() {
            let a = pixels(floor, (pixel % 3) as u32, (pixel / 3) as u32);
            let b = pixels(floor + 1.0, (pixel % 3) as u32, (pixel / 3) as u32);
            let expected =
                std::array::from_fn::<_, 4, _>(|lane| a[lane] + blend * (b[lane] - a[lane]));
            assert_eq!(
                actual.map(f32::to_bits),
                expected.map(f32::to_bits),
                "case={mode_name} time={time:?}"
            );
        }
        let receipts = control.take_feedback().unwrap();
        let receipt = receipts.iter().next().unwrap();
        let actual = (
            receipt.feedback.owner,
            receipt.feedback.snapshot.native_owner(),
        );
        assert_eq!(
            *owner.get_or_insert(actual),
            actual,
            "retain one actual native instance across mode/seek changes"
        );
        assert_eq!(receipt.feedback.snapshot.invocation(), index as u64 + 1);
        drop(control);
        let residency = bank.diagnostics();
        assert_eq!(residency.processor_instances, 1);
        assert!(residency.processor_bytes <= working);
        for native in [floor, floor + 1.0] {
            let requested = TimelineTime::new(native as i64, RATE).unwrap();
            if requested != time {
                assert!(
                    source.requests.contains(&requested),
                    "actual original-source request {requested:?}"
                );
            }
        }
        assert_eq!(
            serde_json::to_value(&restored).unwrap(),
            author,
            "processing must not edit the author mapping"
        );
    }
    assert_eq!(bank.diagnostics().processor_instances, 1);
}

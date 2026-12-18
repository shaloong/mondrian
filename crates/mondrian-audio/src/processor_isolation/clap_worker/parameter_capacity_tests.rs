//! Cold registration controls: no native binary is loaded by these tests.

use super::*;
use crate::{
    AudioProcessorInsertionPoint, AudioProcessorOccurrence, AudioProcessorOccurrenceOwner,
};
use mondrian_core::{AudioChannelLayout, AudioProcessorInstanceId, ProgramOutputId};

fn fixture() -> (
    crate::AudioRenderContract,
    ClapPluginRegistration,
    AudioProcessorInstance,
) {
    // An explicit workload, independent of future product defaults: this is the
    // 16K export quantum which exposed the dense-capacity preparation failure.
    let render = crate::AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: 16_384,
        processing_mode: crate::AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            crate::AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            crate::AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            crate::AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let helper = std::env::current_exe().unwrap();
    let registration = ClapPluginRegistration {
        plugin_id: "org.mondrian.test.parameter-capacity".into(),
        library_path: helper.clone(),
        binary_sha256: [37; 32],
        execution_contract: crate::AudioProcessorExecutionContract::new(
            0,
            crate::AudioProcessorTail::None,
            true,
            true,
            true,
            0,
        )
        .unwrap(),
        main_audio_input: ClapMainAudioInput::Present,
        main_audio_output_id: Some(0),
        auxiliary_inputs: Default::default(),
        auxiliary_outputs: Default::default(),
        parameters: (0..65)
            .map(|id| super::super::ClapParameterDescriptor {
                id,
                name: format!("Lane {id}"),
                min_value: 0.0,
                max_value: 1.0,
                default_value: 0.5,
                current_value: 0.25,
                automatable: true,
                stepped: false,
                enumeration: false,
                read_only: false,
                hidden: false,
                per_note_modulation: false,
            })
            .collect(),
    };
    let instance = author_instance_from_probe(registration.clone(), Some(vec![1]), None).unwrap();
    assert!(instance.parameters.values().all(|parameter| parameter.automation.is_none()));
    (render, registration, instance)
}

fn resolve(
    registration: ClapPluginRegistration,
    instance: &AudioProcessorInstance,
    render: crate::AudioRenderContract,
) -> Result<IsolatedAudioProcessorWorkerSpec, AudioProcessorHostError> {
    let helper = registration.library_path.clone();
    ClapAudioProcessorSpecResolver::new(helper, [registration]).unwrap().resolve(
        crate::AudioProcessorPrepareRequest::new(
            AudioProcessorOccurrence {
                instance_id: AudioProcessorInstanceId::new(),
                owner: AudioProcessorOccurrenceOwner::Output(ProgramOutputId::new()),
                insertion: AudioProcessorInsertionPoint::PreFader,
            },
            &instance.definition,
            &instance.parameters,
            instance.opaque_state.as_ref().map(|state| state.as_slice()),
            render,
        ),
    )
}

fn authored_curve(
    id: mondrian_core::ParameterId,
    keys: usize,
) -> mondrian_core::ExactAutomationCurve {
    use mondrian_core::{ExactAutomationCurve, ExactAutomationKeyframe, TimelineTime};
    let mut curve = ExactAutomationCurve::new(id, 0.25).unwrap();
    for index in 0..keys {
        curve
            .set_keyframe(ExactAutomationKeyframe::linear(
                TimelineTime::new(index as i64, 1).unwrap(),
                0.25 + 0.25 * index as f64,
            ))
            .unwrap();
    }
    curve
}

#[test]
fn sparse_export_parameters_do_not_require_one_event_per_lane_per_sample() {
    let (render, registration, mut instance) = fixture();
    for keys in [None, Some(0), Some(1)] {
        for (id, parameter) in &mut instance.parameters {
            parameter.automation = keys.map(|count| authored_curve(id.clone(), count));
        }
        let spec = resolve(registration.clone(), &instance, render)
            .expect("sparse export registration without native loading");
        assert_eq!(spec.parameter_ids.len(), instance.parameters.len());
        assert_eq!(spec.parameter_event_capacity, instance.parameters.len());
        let layout = super::super::protocol::SharedBlockLayout::with_parameter_event_capacity(
            render.max_block_frames,
            render.channel_count(),
            &spec.auxiliary_inputs,
            spec.parameter_event_capacity,
        )
        .unwrap();
        assert_eq!(layout.event_capacity, 65);
        assert_eq!(layout.total_bytes - layout.events_offset, 65 * 16);
        let generic = super::super::protocol::SharedBlockLayout::new(
            render.max_block_frames,
            render.channel_count(),
            &spec.auxiliary_inputs,
            instance.parameters.len(),
        )
        .unwrap();
        assert_eq!(
            generic.event_capacity,
            65 * 16_384,
            "dense custom-worker default is retained"
        );
    }
}

#[test]
fn mixed_export_events_keep_dense_curve_precision_and_checked_capacity_refusals() {
    let (render, registration, mut instance) = fixture();
    let id = instance.parameters.keys().next().unwrap().clone();
    instance
        .parameters
        .get_mut(&id)
        .unwrap()
        .set_automation(authored_curve(id, 2))
        .unwrap();
    let spec = resolve(registration.clone(), &instance, render).unwrap();
    assert_eq!(
        spec.parameter_event_capacity,
        16_384 + 64,
        "one exact event per sample plus static/retained capacity for all other lanes"
    );
    assert!(spec.clone().with_parameter_event_capacity(65 * 16_384 + 1).is_err());
    for (id, parameter) in &mut instance.parameters {
        parameter.set_automation(authored_curve(id.clone(), 2)).unwrap();
    }
    assert!(matches!(resolve(registration.clone(), &instance, render),
        Err(AudioProcessorHostError::InvalidContract(detail)) if detail.contains("event capacity exceeds")));
    let overflow = crate::AudioRenderContract { max_block_frames: usize::MAX, ..render };
    assert!(matches!(resolve(registration, &instance, overflow),
        Err(AudioProcessorHostError::InvalidContract(detail)) if detail.contains("overflowed")));
}

// Explicit owned metadata control. This test-only resolver declares its fabricated
// registration as probed so Plan preparation cannot launch a native child. It is
// neither third-party evidence nor a replacement for original native/Export gates.
struct NoLoadResolver(ClapAudioProcessorSpecResolver);

impl crate::AudioProcessorResolver for NoLoadResolver {
    fn prepare(
        &self,
        request: crate::AudioProcessorPrepareRequest<'_>,
    ) -> Result<Arc<dyn crate::AudioProcessorFactory>, AudioProcessorHostError> {
        Ok(super::super::IsolatedAudioProcessorFactory::prepare(
            self.0.resolve(request)?.with_native_probe_input_names(None, Vec::new())?,
        )?)
    }
}

#[test]
fn retained_native_author_capacity_allows_static_takeover_and_refuses_curve_growth_before_dsp() {
    use crate::{
        compile_audio_program, AudioCompileRequest, AudioKernelBackend, PreparedAudioPlan,
    };
    use mondrian_core::{
        NativeAudioEditorInsertion, NativeAudioEditorLocator, NativeAudioEditorOccurrenceOwner,
    };
    let (render, registration, instance) = fixture();
    let instance_id = instance.id;
    let resolver = NoLoadResolver(
        ClapAudioProcessorSpecResolver::new(registration.library_path.clone(), [registration])
            .unwrap(),
    );
    let mut sequence = mondrian_timeline::Sequence::new("capacity control");
    sequence.settings.audio_sample_rate = render.sample_rate;
    sequence.settings.audio_channel_layout = render.channel_layout;
    let output = sequence.audio_program.outputs[0].id;
    sequence.audio_program.outputs[0].strip.pre_fader.processors.push(instance);
    let compile = |sequence: &mondrian_timeline::Sequence| {
        Arc::new(compile_audio_program(sequence, AudioCompileRequest::program(output)).unwrap())
    };
    let original = PreparedAudioPlan::prepare_with_processor_resolver(
        compile(&sequence),
        render,
        AudioKernelBackend::ScalarReference,
        &resolver,
    )
    .unwrap();
    let locator = NativeAudioEditorLocator {
        sequence: sequence.id,
        instance: instance_id,
        owner: NativeAudioEditorOccurrenceOwner::Output(output),
        insertion: NativeAudioEditorInsertion::PreFader,
    };
    let id = sequence.audio_program.outputs[0].strip.pre_fader.processors[0]
        .parameters
        .keys()
        .next()
        .unwrap()
        .clone();
    for keys in [0, 1, 2] {
        sequence.audio_program.outputs[0].strip.pre_fader.processors[0]
            .set_parameter_automation(authored_curve(id.clone(), keys))
            .unwrap();
        let next_program = compile(&sequence);
        let next = original.prepare_native_author_parameters(Arc::clone(&next_program), locator);
        if keys < 2 {
            assert_eq!(
                next.unwrap().schedule_summary().maximum_parameter_events_per_block,
                1
            );
        } else {
            assert!(
                matches!(next, Err(crate::AudioCompileError::InvalidPreparedGraph(detail))
                if detail.contains("exceeds retained storage"))
            );
            let fresh = PreparedAudioPlan::prepare_with_processor_resolver(
                next_program,
                render,
                AudioKernelBackend::ScalarReference,
                &resolver,
            )
            .unwrap();
            assert_eq!(
                fresh.schedule_summary().maximum_parameter_events_per_block,
                render.max_block_frames
            );
        }
        assert_eq!(
            original.schedule_summary().maximum_parameter_events_per_block,
            0
        );
    }
}

//! Actual VstSignalFields cost up to a controlled native-signal boundary.
//! No COM, third-party DSP, IPC, device or timing pass threshold is involved.

use super::*;
use crate::processor_isolation::{
    measure_host_allocations_for_test, protocol::SharedParameterEvent,
};
use std::time::Instant;
use vst3_host::audio::{AudioBusConfig, ProcessMusicalReference, ProcessTimelineContext};

const FRAMES: usize = 64;

#[derive(Clone, Copy, Debug)]
enum Pattern {
    NativeOwned,
    UnchangedConstant,
    ChangingConstant,
    TwoPoints,
}

struct NativeBoundary {
    received: Vec<(u32, f64, i32)>,
    timelines: usize,
    processes: usize,
}

impl VstNativeSignal for NativeBoundary {
    fn deliver_parameter_at(&mut self, id: u32, value: f64, offset: i32) -> vst3_host::Result<()> {
        self.received.push((id, value, offset));
        Ok(())
    }

    fn deliver_timeline(
        &mut self,
        context: ProcessTimelineContext,
        reference: Option<ProcessMusicalReference>,
        activity: Option<mondrian_core::TimelineTransportActivity>,
        _cycle: Option<super::ActiveVstCycle>,
    ) -> vst3_host::Result<()> {
        assert_eq!(context.sample_rate, 48_000);
        assert!(reference.is_none() && activity.is_none());
        self.timelines += 1;
        Ok(())
    }

    fn process_buses(&mut self, buffers: &mut BusAudioBuffers) -> vst3_host::Result<()> {
        for (source, destination) in
            buffers.inputs[0].channels.iter().zip(&mut buffers.outputs[0].channels)
        {
            destination.copy_from_slice(source);
        }
        self.processes += 1;
        Ok(())
    }

    fn process_note_buses(
        &mut self,
        _: &mut BusAudioBuffers,
        _: &[PluginEvent],
    ) -> vst3_host::Result<()> {
        panic!("this parameter baseline has no Note ports")
    }
}

fn native_id(lane: usize) -> u32 {
    0x8000_0000 + u32::try_from(lane).expect("bounded lanes") * 17
}

fn payload(lanes: usize) -> Vst3Payload {
    Vst3Payload {
        schema_version: PAYLOAD_VERSION,
        main_audio_input: Vst3MainAudioInput::Present,
        audio_output_count: 1,
        main_audio_output_count: 1,
        event_bus_contract: Vst3EventBusContractV1::empty(),
        binary_path: std::env::temp_dir().join("unopened-vst3-parameter-benchmark"),
        class_id: "0123456789ABCDEF0123456789ABCDEF".into(),
        vendor: None,
        binary_sha256: [1; 32],
        state: None,
        // Native descriptor order need not equal canonical lane order.
        parameters: (0..lanes)
            .rev()
            .map(|lane| Vst3ParameterDescriptor {
                id: native_id(lane),
                name: format!("Continuous {lane}"),
                default_normalized: 0.5,
                step_count: 0,
                can_automate: true,
                read_only: false,
                flags: 1,
            })
            .collect(),
        parameter_ids: (0..lanes).map(native_id).collect(),
    }
}

fn events(pattern: Pattern, lanes: usize) -> Vec<SharedParameterEvent> {
    if matches!(pattern, Pattern::NativeOwned) {
        return Vec::new();
    }
    let active = if matches!(pattern, Pattern::TwoPoints) {
        lanes.min(MAX_EVENTS_PER_BLOCK / 2)
    } else {
        lanes
    };
    let mut result: Vec<_> = (0..active)
        .map(|lane| SharedParameterEvent { lane: lane as u32, sample_offset: 0, value: 0.25 })
        .collect();
    if matches!(pattern, Pattern::TwoPoints) {
        // Interleave lanes by sample time rather than grouping by parameter.
        result.extend((0..active).map(|lane| SharedParameterEvent {
            lane: lane as u32,
            sample_offset: FRAMES as u32 - 1,
            value: 0.75,
        }));
    }
    assert!(result.len() <= MAX_EVENTS_PER_BLOCK);
    result
}

#[test]
#[ignore = "manual actual VST3 adapter baseline; run alone with --exact --ignored --show-output"]
fn vst3_parameter_lowering_baseline() {
    const WARMUP: usize = 4;
    const SAMPLES: usize = 32;
    let profiles = [1, 64, 512, MAX_PARAMETERS];
    for lanes in profiles {
        for pattern in [
            Pattern::NativeOwned,
            Pattern::UnchangedConstant,
            Pattern::ChangingConstant,
            Pattern::TwoPoints,
        ] {
            for round in 0..3 {
                let payload = payload(lanes);
                let ids: Vec<_> = (0..lanes)
                    .map(|lane| {
                        ParameterId::new(format!("vst3.param.{}", native_id(lane))).unwrap()
                    })
                    .collect();
                let render = crate::AudioRenderContract {
                    sample_rate: 48_000,
                    channel_layout: AudioChannelLayout::Stereo,
                    max_block_frames: FRAMES,
                    processing_mode: AudioProcessingMode::Offline,
                    processor_session_scratch_budget_bytes: usize::MAX,
                    public_output_lookahead_budget_frames: 0,
                    compensation_delay_scratch_budget_bytes: 0,
                };
                let auxiliary = AudioProcessorAuxiliaryInputContract::default();
                let note_inputs = crate::AudioProcessorNoteInputContract::default();
                let mut note_events = Vec::new();
                let mut buffers = BusAudioBuffers::new(
                    &AudioBusLayout {
                        inputs: vec![AudioBusConfig { channel_count: 2, active: true }],
                        outputs: vec![AudioBusConfig { channel_count: 2, active: true }],
                    },
                    FRAMES,
                    48_000.0,
                );
                let mut values = vec![None; lanes];
                let mut parameter_input = ParameterInputIndex::new(&payload).unwrap();
                let mut last_end = Some(0);
                let mut native = NativeBoundary {
                    received: Vec::with_capacity(MAX_EVENTS_PER_BLOCK),
                    timelines: 0,
                    processes: 0,
                };
                let mut input = events(pattern, lanes);
                let mut expected = Vec::with_capacity(MAX_EVENTS_PER_BLOCK);
                let mut timings = Vec::with_capacity(SAMPLES);
                for ordinal in 0..WARMUP + SAMPLES {
                    native.received.clear();
                    expected.clear();
                    let scalar = if matches!(pattern, Pattern::ChangingConstant) && ordinal % 2 == 1
                    {
                        0.75
                    } else {
                        0.25
                    };
                    if matches!(pattern, Pattern::ChangingConstant) {
                        input.iter_mut().for_each(|point| point.value = scalar);
                    }
                    let active = if matches!(pattern, Pattern::TwoPoints) {
                        lanes.min(MAX_EVENTS_PER_BLOCK / 2)
                    } else {
                        lanes
                    };
                    if !matches!(pattern, Pattern::NativeOwned)
                        && !(matches!(pattern, Pattern::UnchangedConstant) && ordinal > 0)
                    {
                        for lane in 0..active {
                            expected.push((native_id(lane), scalar, 0));
                            if matches!(pattern, Pattern::TwoPoints) {
                                expected.push((native_id(lane), 0.75, FRAMES as i32 - 1));
                            }
                        }
                    }
                    let source: [f32; FRAMES * 2] =
                        std::array::from_fn(|i| (i as f32 - 31.5) * 0.0625);
                    let mut pcm = source;
                    let start = i64::try_from(ordinal * FRAMES).unwrap();
                    let ((result, elapsed), allocations) = measure_host_allocations_for_test(
                        || {
                            let begin = Instant::now();
                            let result = VstSignalFields {
                                parameter_input: &mut parameter_input,
                            last_parameter_values: &mut values,
                            configuration_phase:
                                &super::super::native_configuration_control::NativeConfigurationPhase::Admitted,
                            payload: &payload,
                            render,
                            buffers: &mut buffers,
                            auxiliary_inputs: &auxiliary,
                            output_layouts: &[],                            last_end: &mut last_end,
                            note_input_contract: &note_inputs,
                            tuning: &vst3_tuning::PreparedTuning::EMPTY,
                            note_events: &mut note_events,
                             tempo_changes: &mut Vec::new(),
                        }
                        .process(
                            &mut native,
                            IsolatedAudioProcessorWorkerBlock::new(
                                start, FRAMES, render, &mut pcm, &auxiliary, &[], &ids, &input,
                            ),
                        );
                            (result, begin.elapsed().as_nanos())
                        },
                    );
                    result.expect("complete actual parameter lowering and PCM adapter call");
                    assert_eq!(
                        allocations, [0; 4],
                        "actual Rust host/controlled-boundary allocations"
                    );
                    assert_eq!(
                        native.received, expected,
                        "independent native IDs/value/offset/order oracle"
                    );
                    assert_eq!(
                        (native.timelines, native.processes),
                        (ordinal + 1, ordinal + 1)
                    );
                    assert_eq!(last_end, Some(start + FRAMES as i64));
                    assert_eq!(pcm.map(f32::to_bits), source.map(f32::to_bits));
                    for (lane, value) in values.iter().enumerate() {
                        let expected = if matches!(pattern, Pattern::NativeOwned) || lane >= active
                        {
                            None
                        } else if matches!(pattern, Pattern::TwoPoints) {
                            Some(0.75)
                        } else {
                            Some(scalar)
                        };
                        assert_eq!(*value, expected, "post-success lane ownership/evidence");
                    }
                    if ordinal >= WARMUP {
                        timings.push(elapsed);
                    }
                }
                println!(
                    "VST3 parameter baseline: {}",
                    serde_json::json!({
                        "lanes":lanes,"events":input.len(),"pattern":format!("{pattern:?}"),
                        "round":round,"samples":SAMPLES,"warmup":WARMUP,
                        "mean_ns":timings.iter().sum::<u128>()/SAMPLES as u128,
                        "min_ns":timings.iter().min(),"max_ns":timings.iter().max(),
                        "rust_allocations":[0,0,0,0],"native_calls":native.processes,
                        "scope":"actual VstSignalFields and controlled native boundary; no COM/plugin/IPC/device/RT target"
                    })
                );
            }
        }
    }
}

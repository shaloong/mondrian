//! Actual parameter staging and the original typed event sort, without native DSP.
//! Measurements have no pass threshold and establish no realtime/device guarantee.

use super::*;
use crate::processor_isolation::{
    clap_parameter_events::ClapParameterLane, measure_host_allocations_for_test,
    protocol::SharedParameterEvent,
};
use clack_host::events::{event_types::ParamValueEvent, Event};
use clack_host::prelude::{ClapId, Pckn};
use mondrian_core::{AudioChannelLayout, ParameterId};
use std::time::Instant;

const FRAMES: usize = 64;

#[derive(Clone, Copy, Debug)]
enum Pattern {
    NativeOwned,
    Constant,
    ChangingConstant,
    TwoPoints,
    EqualTimePairs,
}

fn native_id(lane: usize) -> u32 {
    0x8000_0000 + u32::try_from(lane).expect("bounded lanes") * 17
}

fn scalar(lane: usize, high: bool) -> f64 {
    match (lane % 2, high) {
        (0, false) => -0.25,
        (0, true) => 1.25,
        (_, false) => 3.0,
        (_, true) => 9.0,
    }
}

fn lanes(count: usize) -> Vec<ClapParameterLane> {
    (0..count)
        .map(|lane| {
            if lane.is_multiple_of(2) {
                ClapParameterLane::unmodulated(ClapId::new(native_id(lane)), -2.0, 2.0, false)
            } else {
                ClapParameterLane::unmodulated(ClapId::new(native_id(lane)), 0.0, 15.0, true)
            }
        })
        .collect()
}

fn ids(count: usize) -> Vec<ParameterId> {
    (0..count)
        .map(|lane| ParameterId::new(format!("clap.param.{}", native_id(lane))).unwrap())
        .collect()
}

fn render() -> crate::AudioRenderContract {
    crate::AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: FRAMES,
        processing_mode: crate::AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: usize::MAX,
        public_output_lookahead_budget_frames: 0,
        compensation_delay_scratch_budget_bytes: 0,
    }
}

fn events(pattern: Pattern, count: usize) -> Vec<SharedParameterEvent> {
    if matches!(pattern, Pattern::NativeOwned) {
        return Vec::new();
    }
    let mut events = Vec::with_capacity(count * 2);
    // Reverse raw lane order, and place the later-time group first. Neither
    // native tie ordering nor timestamp ordering may follow the raw record order.
    if matches!(pattern, Pattern::TwoPoints | Pattern::EqualTimePairs) {
        for lane in (0..count).rev() {
            events.push(SharedParameterEvent {
                lane: lane as u32,
                sample_offset: if matches!(pattern, Pattern::TwoPoints) {
                    (FRAMES - 1) as u32
                } else {
                    (FRAMES / 2) as u32
                },
                value: scalar(lane, true),
            });
        }
    }
    for lane in (0..count).rev() {
        events.push(SharedParameterEvent {
            lane: lane as u32,
            sample_offset: if matches!(pattern, Pattern::EqualTimePairs) {
                (FRAMES / 2) as u32
            } else {
                0
            },
            value: scalar(lane, false),
        });
    }
    events
}

#[test]
#[ignore = "manual actual CLAP parameter-stage/sort baseline; no native plugin, device or timing threshold"]
fn clap_parameter_staging_baseline() {
    const WARMUP: usize = 4;
    const SAMPLES: usize = 32;
    for count in [1, 64, 512, 4096] {
        for pattern in [
            Pattern::NativeOwned,
            Pattern::Constant,
            Pattern::ChangingConstant,
            Pattern::TwoPoints,
            Pattern::EqualTimePairs,
        ] {
            for round in 0..3 {
                let parameters = lanes(count);
                let ids = ids(count);
                let auxiliary = AudioProcessorAuxiliaryInputContract::default();
                let mut pcm = [0.125; FRAMES * 2];
                let mut events = events(pattern, count);
                // Match the worker's prepared maximum-frame capacity. This is
                // an isolated stage benchmark, not a preparation/grant proof.
                let mut storage =
                    ClapInputEvents::try_with_parameter_lanes(FRAMES * count, 0, count).unwrap();
                let backing = storage.allocated_bytes().unwrap();
                let mut expected = Vec::with_capacity(count * 2);
                let mut timings = Vec::with_capacity(SAMPLES);
                for ordinal in 0..WARMUP + SAMPLES {
                    let changing_high =
                        matches!(pattern, Pattern::ChangingConstant) && ordinal % 2 == 1;
                    if matches!(pattern, Pattern::ChangingConstant) {
                        for event in &mut events {
                            event.value = scalar(event.lane as usize, changing_high);
                        }
                    }
                    expected.clear();
                    match pattern {
                        Pattern::NativeOwned => (),
                        Pattern::EqualTimePairs => {
                            // Equal-time points retain each lane's original
                            // high-then-low order, within canonical lane order.
                            for lane in 0..count {
                                for high in [true, false] {
                                    expected.push((
                                        (FRAMES / 2) as u32,
                                        native_id(lane),
                                        scalar(lane, high),
                                    ));
                                }
                            }
                        }
                        Pattern::TwoPoints => {
                            for (offset, high) in [(0, false), ((FRAMES - 1) as u32, true)] {
                                for lane in 0..count {
                                    expected.push((offset, native_id(lane), scalar(lane, high)));
                                }
                            }
                        }
                        Pattern::Constant | Pattern::ChangingConstant => {
                            for lane in 0..count {
                                expected.push((0, native_id(lane), scalar(lane, changing_high)));
                            }
                        }
                    }
                    let mut block = IsolatedAudioProcessorWorkerBlock::new(
                        0,
                        FRAMES,
                        render(),
                        &mut pcm,
                        &auxiliary,
                        &[],
                        &ids,
                        &events,
                    );
                    let ((result, elapsed), allocations) =
                        measure_host_allocations_for_test(|| {
                            let start = Instant::now();
                            let result = storage.stage_parameters(&parameters, &block);
                            if result.is_ok() {
                                storage.sort();
                            }
                            (result, start.elapsed())
                        });
                    result.unwrap();
                    assert_eq!(allocations, [0; 4]);
                    assert_eq!(storage.allocated_bytes().unwrap(), backing);
                    let native = storage.as_input();
                    assert_eq!(native.len() as usize, expected.len());
                    for (event, &(offset, id, value)) in native.iter().zip(&expected) {
                        let raw = event
                            .as_event::<ParamValueEvent>()
                            .expect("actual typed CLAP value")
                            .as_raw();
                        assert_eq!((raw.header.time, raw.param_id), (offset, id));
                        assert_eq!(raw.header.size as usize, size_of_val(raw));
                        assert_eq!(raw.header.flags, 0);
                        assert!(raw.cookie.is_null());
                        assert_eq!(
                            (raw.note_id, raw.port_index, raw.channel, raw.key),
                            (-1, -1, -1, -1)
                        );
                        assert_eq!(
                            raw.value.to_bits(),
                            value.to_bits(),
                            "native unit value, no normalization or implicit omission"
                        );
                    }
                    assert!(native.get(expected.len() as u32).is_none());
                    assert!(block
                        .main_interleaved()
                        .iter()
                        .all(|sample| sample.to_bits() == 0.125_f32.to_bits()));
                    if ordinal >= WARMUP {
                        timings.push(elapsed.as_nanos());
                    }
                }
                println!(
                    "CLAP parameter baseline: {}",
                    serde_json::json!({
                        "lanes":count,"events":events.len(),"pattern":format!("{pattern:?}"),
                        "round":round,"samples":SAMPLES,"warmup":WARMUP,
                        "mean_ns":timings.iter().sum::<u128>()/SAMPLES as u128,
                        "min_ns":timings.iter().min().unwrap(),"max_ns":timings.iter().max().unwrap(),
                        "rust_allocations":[0,0,0,0],"prepared_backing_bytes":backing,
                        "scope":"actual CLAP parameter staging and typed sort; no native process/PCM/IPC/device/RT target"
                    })
                );
            }
        }
    }
}

#[test]
fn parameter_lane_shape_refusal_preserves_the_previous_typed_owner() {
    let parameters = lanes(2);
    let ids = ids(1);
    let auxiliary = AudioProcessorAuxiliaryInputContract::default();
    let mut pcm = [0.125; FRAMES * 2];
    let block = IsolatedAudioProcessorWorkerBlock::new(
        0,
        FRAMES,
        render(),
        &mut pcm,
        &auxiliary,
        &[],
        &ids,
        &[],
    );
    let mut storage = ClapInputEvents::try_with_parameter_lanes(1, 0, parameters.len()).unwrap();
    assert!(storage.try_push(ParamValueEvent::new(
        0,
        ClapId::new(17),
        Pckn::match_all(),
        0.5
    )));
    let error = storage.stage_parameters(&parameters, &block).unwrap_err();
    assert!(
        matches!(error, AudioProcessorHostError::Process(reason) if reason == "CLAP parameter lane count changed during processing")
    );
    let native = storage.as_input();
    assert_eq!(native.len(), 1);
    let event = native.get(0).unwrap().as_event::<ParamValueEvent>().unwrap();
    assert_eq!(event.param_id(), Some(ClapId::new(17)));
    assert_eq!(event.value(), 0.5);
}

#[test]
fn parameter_refusal_retains_original_lane_major_prefix_and_error_precedence() {
    const VALUE: &str = "CLAP parameter event violates its admitted contract";
    const CAPACITY: &str = "CLAP parameter events exceed the prepared storage";
    type Point = (u32, u32, f64); // lane, sample offset, author scalar
    let cases: &[(&[Point], &str)] = &[
        (&[(1, 0, f64::NAN), (0, 0, 0.25)], VALUE),
        (&[(1, 0, 0.75), (0, 0, 0.25)], CAPACITY),
        (&[(1, 0, f64::NAN), (0, 0, 0.25), (0, 1, 0.75)], CAPACITY),
        (&[(1, 0, 0.75), (0, 0, 0.25), (0, 1, f64::NAN)], VALUE),
    ];
    let parameters = [
        ClapParameterLane::unmodulated(ClapId::new(native_id(0)), -2.0, 2.0, false),
        ClapParameterLane::unmodulated(ClapId::new(native_id(1)), -2.0, 2.0, false),
    ];
    let ids = ids(2);
    let auxiliary = AudioProcessorAuxiliaryInputContract::default();
    for &(records, reason) in cases {
        let events: Vec<_> = records
            .iter()
            .map(|&(lane, sample_offset, value)| SharedParameterEvent {
                lane,
                sample_offset,
                value,
            })
            .collect();
        let mut pcm = [0.125; FRAMES * 2];
        let block = IsolatedAudioProcessorWorkerBlock::new(
            0,
            FRAMES,
            render(),
            &mut pcm,
            &auxiliary,
            &[],
            &ids,
            &events,
        );
        let mut storage =
            ClapInputEvents::try_with_parameter_lanes(1, 0, parameters.len()).unwrap();
        let error = storage.stage_parameters(&parameters, &block).unwrap_err();
        assert!(matches!(error, AudioProcessorHostError::Process(actual) if actual == reason));
        let native = storage.as_input();
        assert_eq!(native.len(), 1);
        let point = native.get(0).unwrap().as_event::<ParamValueEvent>().unwrap();
        assert_eq!(point.param_id(), Some(ClapId::new(native_id(0))));
        assert_eq!(point.value(), 0.25);
        assert_eq!(point.time(), 0);
    }
}

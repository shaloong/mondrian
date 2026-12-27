use super::*;
use crate::processor_isolation::measure_host_allocations_for_test;
use crate::{AudioProcessingMode, AudioProcessorAuxiliaryInputContract, AudioRenderContract};
use mondrian_core::{AudioChannelLayout, ParameterId};

const FRAMES: usize = 8;

fn render() -> AudioRenderContract {
    AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: FRAMES,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: usize::MAX,
        public_output_lookahead_budget_frames: 0,
        compensation_delay_scratch_budget_bytes: 0,
    }
}

fn values(owner: &ClapInputEvents) -> Vec<(u32, u32, f64)> {
    owner
        .as_input()
        .iter()
        .map(|event| {
            let value = event.as_event::<ParamValueEvent>().expect("typed parameter prefix");
            (value.time(), value.param_id().unwrap().get(), value.value())
        })
        .collect()
}

#[test]
fn prepared_meter_change_precedes_same_sample_automation_and_notes_without_allocation() {
    use clack_host::events::{EventFlags, EventHeader};
    use mondrian_core::{
        AudioSampleRate, MusicalMeterChange, MusicalTimeReference, MusicalTimeSignature,
        MusicalTimeline, TimelineTime, TimelineTransportActivity,
    };

    let contract = render();
    let offset = 3;
    let start = 4_000;
    let sample = start + i64::from(offset);
    // Meter changes exactly half a sample before the event delivery boundary.
    // The initial tempo is one quarter note per second.
    let signature = MusicalTimeSignature::new(7, 8).unwrap();
    let time = TimelineTime::new(2 * sample - 1, 2 * i64::from(contract.sample_rate)).unwrap();
    let prepared = MusicalTimeline::from(
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::ONE)
            .unwrap()
            .with_time_signature(Some(MusicalTimeSignature::new(4, 4).unwrap())),
    )
    .with_meter_changes(vec![MusicalMeterChange { time, signature }].into())
    .unwrap()
    .prepare(AudioSampleRate::new(contract.sample_rate).unwrap())
    .unwrap();
    let [change] = prepared.changes_inside(start..start + FRAMES as i64) else {
        panic!("one prepared interior meter step");
    };
    assert_eq!(change.sample, sample);

    let parameters = [ClapParameterLane::unmodulated(
        ClapId::new(17),
        0.0,
        1.0,
        false,
    )];
    let ids = [ParameterId::new("lane.gain").unwrap()];
    let records = [
        SharedParameterEvent { lane: 0, sample_offset: offset, value: 0.5 },
        SharedParameterEvent { lane: 0, sample_offset: offset - 1, value: 0.25 },
    ];
    let auxiliary = AudioProcessorAuxiliaryInputContract::default();
    let mut pcm = [0.0; FRAMES];
    let block = IsolatedAudioProcessorWorkerBlock::new(
        start,
        FRAMES,
        contract,
        &mut pcm,
        &auxiliary,
        &[],
        &ids,
        &records,
    );
    let mut owner = ClapInputEvents::try_with_transport_capacity(2, 2, 1, 1).unwrap();
    let backing = owner.allocated_bytes().unwrap();
    assert_eq!(
        backing,
        ClapInputEvents::reservation_with_transport(2, 2, 1, 1).unwrap()
    );
    let on = AudioNoteEvent {
        ump_group: 0,
        sample_offset: offset,
        native_note_id: 42,
        port_index: 0,
        channel: 0,
        key: 60,
        payload: crate::AudioNoteInputPayload::On(0.5),
    };
    let off = AudioNoteEvent {
        payload: crate::AudioNoteInputPayload::Off(0.25),
        native_note_id: 41,
        ..on
    };
    let ports = ClapNotePorts {
        prepared: &TEST_NOTE_INPUT_PORTS[..1],
        routes: &[ClapNoteRoute { index: 0, dialect: ClapNoteDialect::Native }],
    };
    let (_, allocations) = measure_host_allocations_for_test(|| {
        owner.stage_parameters(&parameters, &block).unwrap();
        assert!(owner.try_push_note(off, FRAMES, ports, &[]));
        assert!(owner.try_push_note(on, FRAMES, ports, &[]));
        let mut transport = crate::processor_isolation::clap_worker::clap_transport(
            change.sample,
            contract.sample_rate,
            Some(change.reference),
            Some(TimelineTransportActivity::Playing),
        )
        .unwrap();
        transport.header = EventHeader::new_core(
            block.tempo_change_offset(change.sample).unwrap(),
            EventFlags::empty(),
        );
        owner.push_transport(transport).unwrap();
        owner.sort();
    });
    assert_eq!(allocations, [0; 4]);
    assert_eq!(owner.allocated_bytes().unwrap(), backing);
    let events = owner.as_input();
    let mut events = events.iter();
    let prior = events.next().unwrap().as_event::<ParamValueEvent>().unwrap();
    assert_eq!((prior.time(), prior.value()), (offset - 1, 0.25));
    let transport = events.next().unwrap().as_event::<TransportEvent>().unwrap();
    let ticks = |n, d| (n * (1_i64 << 31) + d / 2) / d;
    assert_eq!(transport.time(), offset);
    assert_eq!(
        (
            transport.time_signature_numerator,
            transport.time_signature_denominator
        ),
        (7, 8),
    );
    assert_eq!(transport.bar_number, 1);
    let rate = i64::from(contract.sample_rate);
    assert_eq!(
        transport.bar_start.to_bits(),
        ticks(2 * sample - 1, 2 * rate)
    );
    assert_eq!(transport.song_pos_beats.to_bits(), ticks(sample, rate));
    let seam = events.next().unwrap().as_event::<ParamValueEvent>().unwrap();
    assert_eq!((seam.time(), seam.value()), (offset, 0.5));
    let note_off = events.next().unwrap().as_event::<NoteOffEvent>().unwrap();
    let note_on = events.next().unwrap().as_event::<NoteOnEvent>().unwrap();
    assert_eq!(note_off.time(), offset);
    assert_eq!(note_on.time(), offset);
    assert!(events.next().is_none());
    owner.clear();
    assert!(owner.as_input().is_empty());
}

#[test]
fn staging_reuses_original_ordinals_across_empty_short_and_note_clearing_blocks() {
    let parameters = [
        ClapParameterLane::unmodulated(ClapId::new(17), -2.0, 2.0, false),
        ClapParameterLane::unmodulated(ClapId::new(3), -2.0, 2.0, false),
        ClapParameterLane::unmodulated(ClapId::new(0x8000_0001), -2.0, 2.0, false),
    ];
    let ids: Vec<_> = (0..parameters.len())
        .map(|lane| ParameterId::new(format!("lane.{lane}")).unwrap())
        .collect();
    let full = [
        (2, 7, 1.25),
        (99, 0, f64::NAN),
        (0, 1, 0.5),
        (2, 0, -0.25),
        (1, 3, 0.75),
        (0, 0, 0.25),
    ]
    .map(|(lane, sample_offset, value)| SharedParameterEvent { lane, sample_offset, value });
    let short = [SharedParameterEvent { lane: 2, sample_offset: 2, value: -0.5 }];
    let mut owner = ClapInputEvents::try_with_parameter_lanes(FRAMES, 1, parameters.len()).unwrap();
    let backing = owner.allocated_bytes().unwrap();
    let auxiliary = AudioProcessorAuxiliaryInputContract::default();
    let mut pcm = [0.0; FRAMES];
    for (index, records) in [&full[..], &[], &short[..], &[], &full[..]].into_iter().enumerate() {
        // The next stage must also retire old Note ordinals from this same owner.
        if index == 1 {
            assert!(owner.try_push_note(
                AudioNoteEvent {
                    ump_group: 0,
                    sample_offset: 0,
                    port_index: 0,
                    channel: 0,
                    key: 60,
                    native_note_id: 42,
                    payload: crate::AudioNoteInputPayload::On(0.75),
                },
                FRAMES,
                ClapNotePorts {
                    prepared: &TEST_NOTE_INPUT_PORTS[..1],
                    routes: &[ClapNoteRoute { index: 0, dialect: ClapNoteDialect::Native }]
                },
                &[],
            ));
        }
        let block = IsolatedAudioProcessorWorkerBlock::new(
            0,
            FRAMES,
            render(),
            &mut pcm,
            &auxiliary,
            &[],
            &ids,
            records,
        );
        let (result, allocations) = measure_host_allocations_for_test(|| {
            owner.stage_parameters(&parameters, &block)?;
            owner.sort();
            Ok::<_, AudioProcessorHostError>(())
        });
        result.unwrap();
        assert_eq!(allocations, [0; 4]);
        assert_eq!(owner.allocated_bytes().unwrap(), backing);
        let expected = match index {
            0 | 4 => vec![
                (0, 17, 0.25),
                (0, 0x8000_0001, -0.25),
                (1, 17, 0.5),
                (3, 3, 0.75),
                (7, 0x8000_0001, 1.25),
            ],
            2 => vec![(2, 0x8000_0001, -0.5)],
            _ => Vec::new(),
        };
        assert_eq!(values(&owner), expected);
    }
}

#[test]
fn overflow_witness_validates_offset_before_capacity_without_exposing_raw_slots() {
    let parameters = [
        ClapParameterLane::unmodulated(ClapId::new(17), -2.0, 2.0, false),
        ClapParameterLane::unmodulated(ClapId::new(3), -2.0, 2.0, false),
    ];
    let ids = [
        ParameterId::new("lane.first").unwrap(),
        ParameterId::new("lane.second").unwrap(),
    ];
    let auxiliary = AudioProcessorAuxiliaryInputContract::default();
    for (limit, offset, expected) in [
        (
            0,
            FRAMES as u32,
            "CLAP parameter event violates its admitted contract",
        ),
        (0, 0, "CLAP parameter events exceed the prepared storage"),
        (
            2,
            FRAMES as u32,
            "CLAP parameter event violates its admitted contract",
        ),
        (2, 0, "CLAP parameter events exceed the prepared storage"),
    ] {
        // Lane1 is the witness after two lane0 points, despite appearing first
        // in the raw frame. A zero-capacity owner witnesses the first lane0 point.
        let records = [
            SharedParameterEvent { lane: 1, sample_offset: offset, value: 0.75 },
            SharedParameterEvent {
                lane: 0,
                sample_offset: if limit == 0 { offset } else { 1 },
                value: 0.25,
            },
            SharedParameterEvent { lane: 0, sample_offset: 0, value: 0.5 },
        ];
        let mut owner =
            ClapInputEvents::try_with_parameter_lanes(limit, 0, parameters.len()).unwrap();
        let mut pcm = [0.0; FRAMES];
        let block = IsolatedAudioProcessorWorkerBlock::new(
            0,
            FRAMES,
            render(),
            &mut pcm,
            &auxiliary,
            &[],
            &ids,
            &records,
        );
        let error = owner.stage_parameters(&parameters, &block).unwrap_err();
        assert!(matches!(error, AudioProcessorHostError::Process(reason) if reason == expected));
        assert_eq!(
            values(&owner),
            if limit == 0 {
                Vec::new()
            } else {
                vec![(1, 17, 0.25), (0, 17, 0.5)]
            }
        );
        assert_eq!(owner.events.len(), owner.ordinals.len());
    }
}

#[test]
fn prepared_lane_backing_is_charged_once_and_independent_of_frame_capacity() {
    let lanes = 3;
    let notes = 2;
    let index_bytes = Layout::array::<ParameterLane>(lanes).unwrap().size();
    let small = ClapInputEvents::try_with_parameter_lanes(FRAMES * lanes, notes, lanes).unwrap();
    let large =
        ClapInputEvents::try_with_parameter_lanes(FRAMES * lanes * 2, notes, lanes).unwrap();
    for (owner, limit) in [(&small, FRAMES * lanes), (&large, FRAMES * lanes * 2)] {
        assert_eq!(
            owner.allocated_bytes().unwrap(),
            ClapInputEvents::prepared_reservation_bytes(limit, notes, lanes).unwrap()
        );
        assert_eq!(
            owner.allocated_bytes().unwrap()
                - ClapInputEvents::reservation_bytes(limit, notes).unwrap(),
            index_bytes
        );
    }
    assert_eq!(
        large.allocated_bytes().unwrap() - small.allocated_bytes().unwrap(),
        FRAMES * lanes * (size_of::<ParamValueEvent>() + size_of::<InputOrdinal>())
    );
    assert_eq!(
        ClapInputEvents::try_with_parameter_lanes(0, 0, 0)
            .unwrap()
            .allocated_bytes()
            .unwrap(),
        0
    );
    assert!(
        ClapInputEvents::try_with_parameter_lanes(0, 0, CLAP_PARAMETER_INPUT_EVENTS + 1).is_err()
    );
    assert!(ClapInputEvents::prepared_reservation_bytes(usize::MAX, 0, lanes).is_err());
    assert!(ClapInputEvents::prepared_reservation_bytes(0, 0, usize::MAX).is_err());
}

#[test]
fn unwinding_staging_retires_unconverted_ordinals_and_partial_typed_events() {
    let mut owner = ClapInputEvents::try_with_parameter_lanes(3, 0, 2).unwrap();
    assert!(owner.try_push(ParamValueEvent::new(
        0,
        ClapId::new(17),
        Pckn::match_all(),
        0.5
    )));
    owner.ordinals.resize(
        3,
        InputOrdinal {
            stream_index: u32::MAX,
            stream_ordinal: 0,
            phase: PARAMETER_PHASE,
            sub_event: 0,
            reserved: [0; 2],
        },
    );
    let backing = owner.allocated_bytes().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut stage = ParameterStage {
            events: &mut owner.events,
            ordinals: &mut owner.ordinals,
            converted: 0,
        };
        stage.converted = 1;
        stage.events.push(ParamValueEvent::new(
            1,
            ClapId::new(3),
            Pckn::match_all(),
            0.25,
        ));
        panic!("stop between typed insertion and ordinal publication");
    }));
    assert!(result.is_err());
    assert_eq!(values(&owner), [(0, 17, 0.5)]);
    assert_eq!(owner.events.len(), 1);
    assert_eq!(owner.ordinals.len(), 1);
    assert_eq!(owner.allocated_bytes().unwrap(), backing);
}

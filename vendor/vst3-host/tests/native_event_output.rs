//! Independent VST3 event-output compatibility gate.

use vst3_host::audio::{ProcessMusicalReference, ProcessTimelineContext};
use vst3_host::{PluginEvent, PluginEventData, Vst3Host};

#[test]
#[ignore = "requires the published Stochas 1.4.0 VST3 bundle in MONDRIAN_STOCHAS_VST3"]
fn stochas_midi_thru_preserves_output_offsets_across_short_chunks() -> vst3_host::Result<()> {
    const RATE: u32 = 48_000;
    const CHUNK: usize = 64;
    const FRAMES: usize = 2 * CHUNK + 9;
    const ON: i32 = CHUNK as i32 + 1;
    const OFF: i32 = FRAMES as i32 - 1;
    let bundle = std::env::var_os("MONDRIAN_STOCHAS_VST3").expect("Stochas 1.4.0 VST3 bundle");
    let mut host = Vst3Host::builder()
        .sample_rate(f64::from(RATE))
        .block_size(CHUNK)
        .build()?;
    let mut plugin = host.load_plugin(bundle)?;

    // Stochas defaults to MIDI Thru None. Use the publisher's own 1.4.0
    // state field (None = 1, All = 3), with its surrounding stream unchanged.
    let mut state = plugin.save_state()?;
    let field = br#"midipass val="1""#;
    let index = state
        .windows(field.len())
        .position(|value| value == field)
        .expect("MIDI Thru");
    state[index + field.len() - 2] = b'3';
    plugin.load_state(&state)?;
    let enabled = br#"midipass val="3""#;
    assert!(plugin
        .save_state()?
        .windows(enabled.len())
        .any(|value| value == enabled));

    let mut buffers = plugin.create_bus_audio_buffers(FRAMES)?;
    let reference = ProcessMusicalReference::new(0, 1, 1, 2)
        .unwrap()
        .with_time_signature(4, 4)
        .unwrap();
    let event = |sample_offset, data| PluginEvent {
        bus_index: 0,
        sample_offset,
        ppq_position: 0.0,
        flags: 0,
        data,
    };
    let notes = [
        event(
            ON,
            PluginEventData::NoteOn {
                channel: 0,
                pitch: 61,
                tuning: 0.0,
                velocity: 0.625,
                length: 0,
                note_id: 1,
            },
        ),
        event(
            OFF,
            PluginEventData::NoteOff {
                channel: 0,
                pitch: 61,
                tuning: 0.0,
                velocity: 0.0,
                note_id: 1,
            },
        ),
    ];

    plugin.start_processing()?;
    let mut output = Vec::with_capacity(notes.len());
    for sample_position in [0, FRAMES as i64] {
        {
            let mut borrowed = plugin.split_editor_processing()?;
            borrowed.processor.set_process_musical_timeline_context(
                ProcessTimelineContext {
                    sample_position,
                    sample_rate: RATE,
                },
                reference,
            )?;
            borrowed.processor.set_process_playing(true)?;
            borrowed.processor.process_bus_audio_with_output_events(
                &mut buffers,
                Some(&notes),
                &[],
                &mut output,
            )?;
        }
        let [on, off] = output.as_slice() else {
            panic!("expected one Note On and one Note Off: {output:?}")
        };
        assert_eq!((on.bus_index, on.sample_offset), (0, ON));
        assert_eq!((off.bus_index, off.sample_offset), (0, OFF));
        assert!(matches!(
            on.data,
            PluginEventData::NoteOn {
                channel: 0,
                pitch: 61,
                note_id: -1,
                ..
            }
        ));
        assert!(matches!(
            off.data,
            PluginEventData::NoteOff {
                channel: 0,
                pitch: 61,
                note_id: -1,
                ..
            }
        ));
        assert!(plugin.take_output_events().is_empty());
    }
    plugin.stop_processing()?;
    Ok(())
}

//! Shared public Runtime/Graph GUI acceptance; format policy stays in each case.
#[path = "native_gui_author.rs"]
mod author;
#[cfg(target_os = "linux")]
#[path = "native_gui_x11.rs"]
mod native_window;
#[path = "native_gui_pcm.rs"]
mod pcm;
use super::support::{sample, Census, Signal};
use mondrian_audio::{
    AudioContinuityEpoch, AudioNativeProcessorAddress, AudioProcessorInsertionPoint,
    AudioProcessorOccurrence, AudioProcessorOccurrenceOwner, AudioProcessorResolver,
    AudioProgramRuntime, AudioRenderContract, AudioRuntimeResourceGrant,
    AudioSessionCursorIdentity, AudioStateEntry,
};
use mondrian_core::{
    AssetId, AudioOwnerInstallationSource, AudioSourceComponentId, ExecutionCancellationToken,
    NativeAudioEditorControlIntent as Intent, NativeAudioEditorControlOutcome as Outcome,
    NativeAudioEditorInsertion, NativeAudioEditorLocator, NativeAudioEditorOccurrenceOwner,
    NativeAudioEditorTarget, NativeAudioEditorTitle, NativeChildSettlementRegistrar, Rational,
    TimelineTime,
};
use mondrian_timeline::{audio::AudioProcessorInstance, Clip, Sequence};
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

fn address(target: NativeAudioEditorTarget) -> AudioNativeProcessorAddress {
    let NativeAudioEditorOccurrenceOwner::Output(output) = target.owner else {
        panic!("selected output occurrence");
    };
    assert_eq!(target.insertion, NativeAudioEditorInsertion::PreFader);
    AudioNativeProcessorAddress {
        root: AudioSessionCursorIdentity {
            prepared_plan_id: target.root_plan,
            session_id: target.root_session,
        },
        local: AudioSessionCursorIdentity {
            prepared_plan_id: target.local_plan,
            session_id: target.local_session,
        },
        occurrence: AudioProcessorOccurrence {
            instance_id: target.instance,
            owner: AudioProcessorOccurrenceOwner::Output(output),
            insertion: AudioProcessorInsertionPoint::PreFader,
        },
        epoch: target.continuity_epoch.map(AudioContinuityEpoch::new),
    }
}

pub fn effect_sequence(
    author: AudioProcessorInstance,
    render: AudioRenderContract,
) -> (Sequence, AssetId, NativeAudioEditorLocator) {
    let instance = author.id;
    let asset = AssetId::new();
    let mut sequence = Sequence::new("Official GUI Runtime");
    sequence.settings.frame_rate = Rational::FPS_24;
    sequence.settings.audio_channel_layout = render.channel_layout;
    sequence.settings.audio_sample_rate = render.sample_rate;
    for channel in sequence.audio_program.track_channels.values_mut() {
        channel.strip.input_trim_db = 0.0;
        channel.strip.fader_db = 0.0;
        channel.strip.fader_automation = None;
    }
    for output in sequence.audio_program.outputs.iter_mut() {
        output.strip.input_trim_db = 0.0;
        output.strip.fader_db = 0.0;
        output.strip.fader_automation = None;
    }
    sequence
        .add_media_audio_clip(
            sequence.audio_tracks[0].id,
            Clip::new(asset, TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
            AudioSourceComponentId::primary(),
        )
        .unwrap();
    let output = sequence.audio_program.outputs[0].id;
    sequence.audio_program.outputs[0].strip.pre_fader.processors.push(author);
    let serialized = serde_json::to_vec(&sequence).unwrap();
    let sequence: Sequence = serde_json::from_slice(&serialized).unwrap();
    let locator = NativeAudioEditorLocator {
        sequence: sequence.id,
        instance,
        owner: NativeAudioEditorOccurrenceOwner::Output(output),
        insertion: NativeAudioEditorInsertion::PreFader,
    };
    (sequence, asset, locator)
}

pub struct GuiExpectations {
    pub gain: f32,
    /// Explicit foreign DSP settling interval. Every transient sample is still
    /// checked for finite, bounded output; steady output uses the exact oracle.
    pub settling_frames: usize,
    pub resizable: bool,
    pub accept_value_rescans: bool,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
pub enum GuiTextSelection {
    ControlA,
    #[allow(
        dead_code,
        reason = "CLAP and VST3 compile this shared source as separate test binaries"
    )]
    HomeShiftEnd,
}

#[cfg(target_os = "linux")]
pub struct GuiValueEdit {
    pub parameter: mondrian_core::ParameterId,
    pub text: String,
    pub native_value: f64,
    pub gain: f32,
    pub settling_frames: usize,
    pub field_point: fn(u32, u32) -> (i16, i16),
    pub selection: GuiTextSelection,
}

pub fn exercise_gui_runtime(
    sequence: &Sequence,
    asset: AssetId,
    resolver: &dyn AudioProcessorResolver,
    render: AudioRenderContract,
    locator: NativeAudioEditorLocator,
    expected: GuiExpectations,
) {
    exercise_gui_runtime_with_edit(
        sequence,
        asset,
        resolver,
        render,
        locator,
        expected,
        #[cfg(target_os = "linux")]
        None,
    );
}

pub fn exercise_gui_runtime_with_edit(
    sequence: &Sequence,
    asset: AssetId,
    resolver: &dyn AudioProcessorResolver,
    render: AudioRenderContract,
    locator: NativeAudioEditorLocator,
    expected: GuiExpectations,
    #[cfg(target_os = "linux")] edit: Option<GuiValueEdit>,
) {
    let GuiExpectations {
        gain,
        settling_frames,
        resizable,
        accept_value_rescans,
    } = expected;
    assert!(gain.is_finite() && gain >= 0.0);
    #[cfg(not(target_os = "linux"))]
    let _ = resizable;
    let before = serde_json::to_value(sequence).unwrap();
    let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
        sequence,
        &[],
        &Signal {
            asset,
            layout: render.channel_layout,
            rate: render.sample_rate,
        },
        resolver,
        render,
        None,
        AudioRuntimeResourceGrant::new(1, 96 * 1024 * 1024, 48 * 1024 * 1024),
    )
    .unwrap();
    let census = Arc::new(Census::default());
    let registrar = NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
    runtime.bind_native_child_settlement(&registrar).unwrap();
    let installation = AudioOwnerInstallationSource::new();
    let (owner, verifier) = installation.register().unwrap();
    runtime.bind_native_owner_installation(verifier).unwrap();
    let claim = installation
        .reserve_install(&owner, None)
        .and_then(|r| installation.begin_commit(r))
        .unwrap()
        .commit()
        .unwrap();
    let cancel = ExecutionCancellationToken::new();
    assert_eq!(
        runtime.install_native_owner_bindings(&claim, &cancel).unwrap(),
        1
    );
    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(1),
            start_sample: 0,
        })
        .unwrap();
    let mut author =
        author::AuthorConsumer::new(sequence, installation, locator, accept_value_rescans);
    #[cfg(target_os = "linux")]
    if let Some(edit) = &edit {
        author.allow_static_edit(edit.parameter.clone());
    }
    let mut pcm = pcm::PcmOracle::new(render, gain, settling_frames);
    pcm.settle(&mut runtime, &mut author, &cancel);
    pcm.check(&mut runtime, &mut author, &cancel, 17);
    #[cfg(target_os = "linux")]
    let probe = native_window::Probe::connect();
    for cycle in 0..3 {
        let title = format!("Mondrian GUI reference {} {cycle}", locator.instance);
        let outcome = runtime
            .control_native_editor(
                Intent::ResolveAndOpen {
                    locator,
                    title: NativeAudioEditorTitle::new(title.clone()).unwrap(),
                },
                &cancel,
            )
            .unwrap();
        let Outcome::Opened { target, width, height } = outcome else {
            panic!("actual foreign view must open: {outcome:?}")
        };
        assert!(width > 0 && height > 0);
        let actual = author.observe(&mut runtime, target);
        #[cfg(target_os = "linux")]
        let window = {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                author.poll(&mut runtime, &cancel);
                if let Some(window) = probe.find(&title) {
                    // Mapping through a real WM and resize negotiation are
                    // asynchronous. Require the exact accepted bounds and
                    // actual paint within the original deadline.
                    if probe.size(window) == (width, height)
                        && probe.foreign_view_is_painted(window)
                    {
                        break window;
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "real foreign child must paint through native main service: {:?}",
                    probe.describe_windows()
                );
                std::thread::yield_now();
            }
        };
        for frames in [31, 64, 23] {
            pcm.check(&mut runtime, &mut author, &cancel, frames);
        }
        #[cfg(target_os = "linux")]
        if cycle == 0
            && let Some(edit) = &edit
        {
            let before_values = author.value_callbacks;
            let before_handoffs = author.handoffs;
            let deadline = Instant::now() + Duration::from_secs(3);
            while !probe.owns_keyboard_focus(window) {
                author.poll(&mut runtime, &cancel);
                assert!(
                    Instant::now() < deadline,
                    "mapped native owner must acquire keyboard focus"
                );
                std::thread::yield_now();
            }
            probe.replace_field_text(
                window,
                (edit.field_point)(width, height),
                &edit.text,
                edit.selection,
                deadline,
                || {
                    author.poll(&mut runtime, &cancel);
                    author.observe(&mut runtime, author.target.unwrap());
                    // XEmbed keeps actual X focus on the host's proxy; a
                    // foreign viewport need not own it. The canonical Value,
                    // original Source/Ack and changed PCM below prove delivery.
                },
            );
            while author.value_callbacks == before_values
                || author.handoffs == before_handoffs
                || !author.has_coherent_value()
                || !author.source_closed(&mut runtime, &cancel)
            {
                author.poll(&mut runtime, &cancel);
                assert!(
                    Instant::now() < deadline,
                    "real editor input must publish a complete canonical value and Ack; value_callbacks={}, handoffs={}, source={:?}; {}",
                    author.value_callbacks, author.handoffs,
                    runtime.validate_native_author_source_closed(&cancel),
                    probe.input_failure_context(window),
                );
                std::thread::yield_now();
            }
            author.assert_static_value(&edit.parameter, edit.native_value);
            pcm.change_gain(edit.gain, edit.settling_frames);
            pcm.settle(&mut runtime, &mut author, &cancel);
            pcm.check(&mut runtime, &mut author, &cancel, 17);
            println!("native GUI edit verified: value_callbacks={}, canonical_handoffs={}; actual keyboard input, unchanged owner and Source installation/Ack",
                     author.value_callbacks - before_values, author.handoffs - before_handoffs);
        }
        assert_eq!(author.observe(&mut runtime, author.target.unwrap()), actual);
        #[cfg(target_os = "linux")]
        {
            // Stimulus derives from actual opened bounds, not plugin defaults.
            probe.request_resize(window, width + 17, height + 9);
            let deadline = Instant::now() + Duration::from_secs(3);
            if resizable {
                loop {
                    author.poll(&mut runtime, &cancel);
                    let outcome = runtime
                        .control_native_editor(
                            Intent::ResolveAndOpen {
                                locator,
                                title: NativeAudioEditorTitle::new(title.clone()).unwrap(),
                            },
                            &cancel,
                        )
                        .unwrap();
                    let Outcome::Opened {
                        target: retained,
                        width: accepted_width,
                        height: accepted_height,
                    } = outcome
                    else {
                        panic!("existing resized editor must remain open: {outcome:?}")
                    };
                    assert_eq!(retained, author.target.unwrap());
                    let accepted = (accepted_width, accepted_height);
                    if accepted != (width, height)
                        && probe.size(window) == accepted
                        && probe.foreign_view_fills_parent(window)
                        && probe.foreign_view_is_painted(window)
                    {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "negotiated size must reach the actual native child"
                    );
                    std::thread::yield_now();
                }
                pcm.check(&mut runtime, &mut author, &cancel, 11);
            } else {
                while probe.size(window) != (width, height) {
                    author.poll(&mut runtime, &cancel);
                    assert!(
                        Instant::now() < deadline,
                        "fixed native view bounds must be honored"
                    );
                }
            }
            assert_eq!(author.observe(&mut runtime, author.target.unwrap()), actual);
            if cycle == 2 {
                probe.request_close(window);
                let deadline = Instant::now() + Duration::from_secs(3);
                while probe.find(&title).is_some() {
                    author.poll(&mut runtime, &cancel);
                    assert!(
                        Instant::now() < deadline,
                        "native user close must finish actual view removal"
                    );
                }
            }
        }
        let current = author.target.unwrap();
        assert!(
            matches!(runtime.control_native_editor(Intent::Close { target: current }, &cancel).unwrap(), Outcome::Closed { target: closed } if closed == current)
        );
        #[cfg(target_os = "linux")]
        assert!(
            probe.find(&title).is_none(),
            "confirmed close retires its actual parent"
        );
        assert_eq!(author.observe(&mut runtime, current), actual);
        pcm.check(&mut runtime, &mut author, &cancel, 19);
        author.poll(&mut runtime, &cancel);
        runtime.validate_native_author_source_closed(&cancel).unwrap();
        assert_eq!(serde_json::to_value(sequence).unwrap(), before);
    }
    drop(runtime);
    drop(registrar);
    let counts = census.lock();
    assert!(!counts.unavailable);
    assert_eq!((counts.scopes, counts.children), (0, 0));
    assert!(counts.settled >= 1);
    let position = pcm.position;
    let held_requests = pcm.held_requests;
    println!(
        "native GUI verified: frames={position}, cycles=3, coherent_handoffs={}, rescan_values={}, held_requests={held_requests}; same object, canonical author and settled children",
        author.handoffs, author.scanned_values,
    );
}

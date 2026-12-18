//! Published VST3 automation with an independent, same-partition SDK oracle.

use super::*;
use crate::{
    AudioContinuityEpoch, AudioDecodedSource, AudioMediaResolver, AudioProgramRuntime,
    AudioRuntimeResourceGrant, AudioStateEntry, ResolvedAudioSource,
};
use mondrian_core::{
    AssetId, AudioOwnerInstallationSource, AudioSourceComponentId, AutomationSegmentInterpolation,
    ExactAutomationCurve, ExactAutomationKeyframe, ExecutionCancellationToken, TimelineTime,
};
use mondrian_timeline::{AudioProcessorInstance, Clip, Sequence};

const BLOCK: usize = 64;
const FRAMES: usize = 4096;
const PARTITIONS: [(&str, &[usize]); 2] = [("fixed", &[BLOCK]), ("varied", &[17, 31, 16])];

fn path(key: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(key).unwrap_or_else(|| panic!("{key} is required")))
}

fn catalog() -> DiscoveredVst3AudioProcessorSpecResolver {
    DiscoveredVst3AudioProcessorSpecResolver::discover(
        path("MONDRIAN_VST3_TEST_HELPER"),
        [path("MONDRIAN_DUSK_EQ_VST3")],
    )
    .unwrap()
}

fn create_effect(
    catalog: &DiscoveredVst3AudioProcessorSpecResolver,
    render: AudioRenderContract,
) -> AudioProcessorInstance {
    let [descriptor]: [_; 1] = catalog.descriptors().try_into().expect("one published plugin");
    assert_eq!(descriptor.name, "4K EQ 2");
    assert_eq!(descriptor.version.as_deref(), Some("1.0.6"));
    catalog.create_instance(&descriptor.class_id, render, None).unwrap()
}

fn render_contract() -> AudioRenderContract {
    AudioRenderContract {
        max_block_frames: BLOCK,
        processor_session_scratch_budget_bytes: 4 * 1024 * 1024,
        ..test_render_contract()
    }
}

fn input_sample(sample: i64) -> f32 {
    ((sample % 59) as i32 - 29) as f32 / 512.0
}

fn gain_at(sample: usize) -> f64 {
    f64::from(0.375 + (sample % 96) as f32 / 384.0)
}

fn oracle_pcm(file: &str) -> Vec<f32> {
    let bytes = std::fs::read(path("MONDRIAN_DUSK_EQ_DENSE_REFERENCE").join(file)).unwrap();
    assert_eq!(bytes.len(), FRAMES * size_of::<f32>());
    let pcm: Vec<_> = bytes
        .chunks_exact(size_of::<f32>())
        .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()))
        .collect();
    assert!(pcm.iter().any(|x| x.abs() > 1e-4));
    pcm
}

struct ControllerReference {
    id: u32,
    steps: u32,
    normalized: f64,
    plain: f64,
    display: String,
}

fn controller_reference() -> std::collections::BTreeMap<String, ControllerReference> {
    let raw =
        std::fs::read_to_string(path("MONDRIAN_DUSK_EQ_DENSE_REFERENCE").join("controller.tsv"))
            .unwrap();
    let rows: std::collections::BTreeMap<_, _> = raw
        .lines()
        .map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            let [name, id, steps, normalized, plain, display] = fields.as_slice() else {
                panic!("invalid SDK controller reference row {line:?}");
            };
            let units: Vec<_> = display
                .split_ascii_whitespace()
                .map(|unit| u16::from_str_radix(unit, 16).unwrap())
                .collect();
            (
                name.to_string(),
                ControllerReference {
                    id: id.parse().unwrap(),
                    steps: steps.parse().unwrap(),
                    normalized: normalized.parse().unwrap(),
                    plain: plain.parse().unwrap(),
                    display: String::from_utf16(&units).unwrap(),
                },
            )
        })
        .collect();
    assert_eq!(rows.len(), 4);
    rows
}

fn verify_controller_fact(
    processor: &mut dyn crate::AudioProcessor,
    binding: crate::NativeAudioObjectBindRequest,
    expected: &ControllerReference,
) {
    use mondrian_core::NativeAudioParameterObservationOrigin as Origin;
    let query = processor.query_native_parameter(binding, expected.id).unwrap();
    let (revision, facts) = query.expect("current native controller presentation");
    let [fact] = facts.as_slice() else {
        panic!("exactly one bound parameter was requested: {facts:?}");
    };
    assert_eq!(
        fact.parameter.as_str(),
        format!("vst3.param.{}", expected.id)
    );
    assert_eq!(fact.revision, revision);
    assert_eq!(fact.origin, Origin::MainQuery { rescan_flags: 0 });
    let author_value = if expected.steps == 0 {
        expected.normalized
    } else {
        (expected.normalized * f64::from(expected.steps)).round()
    };
    assert_eq!(fact.author_value_bits, Some(author_value.to_bits()));
    assert_eq!(fact.value_bits, Some(expected.plain.to_bits()));
    assert_eq!(fact.display.as_deref(), Some(expected.display.as_str()));
}

fn open_eq_controller(
    catalog: &DiscoveredVst3AudioProcessorSpecResolver,
    effect: &AudioProcessorInstance,
    render: AudioRenderContract,
) -> (
    Box<dyn crate::AudioProcessor>,
    crate::NativeAudioObjectBindRequest,
    Vec<ParameterId>,
) {
    let spec = catalog
        .resolve(AudioProcessorPrepareRequest::new(
            AudioProcessorOccurrence {
                instance_id: effect.id,
                owner: AudioProcessorOccurrenceOwner::Output(ProgramOutputId::new()),
                insertion: AudioProcessorInsertionPoint::PreFader,
            },
            &effect.definition,
            &effect.parameters,
            effect.opaque_state.as_ref().map(AsRef::as_ref),
            render,
        ))
        .unwrap();
    let ids = spec.parameter_ids.clone();
    let mut processor = IsolatedAudioProcessorFactory::prepare(spec).unwrap().create(None).unwrap();
    processor.enter_state(0).unwrap();
    let binding = crate::NativeAudioObjectBindRequest {
        binding: mondrian_core::AudioProcessorBindingId::new(),
        expected_object: processor.native_audio_object_observation().unwrap().unwrap(),
    };
    assert!(matches!(
        processor.bind_native_audio_object(binding).unwrap(),
        crate::NativeAudioObjectBindOutcome::Bound(_)
    ));
    (processor, binding, ids)
}

#[test]
#[ignore = "requires a matching worker, 4K EQ 2 VST3 1.0.6, and independent SDK controller facts"]
fn published_vst3_eq_controller_text_tracks_current_owner_and_restored_state() {
    let catalog = catalog();
    let render = render_contract();
    let mut effect = create_effect(&catalog, render);
    let expected = controller_reference();
    let changed = &expected["gain-changed"];
    let gain = ParameterId::new(format!("vst3.param.{}", changed.id)).unwrap();
    // A time-varying curve reserves this lane without evaluating a static
    // configuration in the disposable discovery instance.
    let initial = expected["gain-default"].normalized;
    let mut curve = ExactAutomationCurve::new(gain.clone(), initial).unwrap();
    curve
        .paste_keyframes(&[
            ExactAutomationKeyframe::linear(TimelineTime::ZERO, initial),
            ExactAutomationKeyframe::linear(
                TimelineTime::new(1, i64::from(render.sample_rate)).unwrap(),
                changed.normalized,
            ),
        ])
        .unwrap();
    effect.set_parameter_automation(curve).unwrap();
    let (mut live, live_binding, ids) = open_eq_controller(&catalog, &effect, render);
    verify_controller_fact(live.as_mut(), live_binding, &expected["gain-default"]);
    verify_controller_fact(
        live.as_mut(),
        live_binding,
        &expected["oversampling-default"],
    );

    let gain_lane = ids.iter().position(|id| *id == gain).unwrap();
    let mut ranges = vec![0..0; ids.len()];
    ranges[gain_lane] = 0..1;
    let events = [AudioParameterEvent { sample_offset: 1, value: changed.normalized }];
    let mut audio = TestAudioIo { main: vec![0.0; BLOCK * 2], auxiliary: Vec::new() };
    live.process(
        AudioProcessorProcessContext::new(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: BLOCK,
            },
            AudioSampleRate::new(render.sample_rate).unwrap(),
            render.channel_layout,
            render.processing_mode,
            AudioKernelBackend::ScalarReference,
        ),
        &mut audio,
        AudioParameterEventBatch::new(0, BLOCK, &ids, &ranges, &events),
    )
    .unwrap();
    verify_controller_fact(live.as_mut(), live_binding, changed);
    assert_eq!(
        live.native_audio_object_observation().unwrap(),
        Some(live_binding.expected_object)
    );

    // Reopen the real native state. The latency-changing 1x setting forces
    // the original preparation path to capture and restore its edited seed.
    let saved = effect.opaque_state.as_ref().expect("published native state").to_vec();
    let class_id = &catalog.descriptors()[0].class_id;
    let mut reopened = catalog.create_instance(class_id, render, Some(saved)).unwrap();
    let one_x = &expected["oversampling-1x"];
    let oversampling = ParameterId::new(format!("vst3.param.{}", one_x.id)).unwrap();
    reopened
        .set_parameter_automation(ExactAutomationCurve::new(oversampling, 0.0).unwrap())
        .unwrap();
    let (mut fresh, fresh_binding, _) = open_eq_controller(&catalog, &reopened, render);
    assert_ne!(
        fresh_binding.expected_object.process_id(),
        live_binding.expected_object.process_id()
    );
    assert_eq!(
        fresh.query_native_parameter(live_binding, changed.id).unwrap(),
        Err(mondrian_core::NativeAudioParameterQueryRefusal::OwnerChanged)
    );
    verify_controller_fact(fresh.as_mut(), fresh_binding, &expected["gain-default"]);
    verify_controller_fact(fresh.as_mut(), fresh_binding, one_x);
}

#[test]
#[ignore = "requires a matching worker, 4K EQ 2 VST3 1.0.6, and independent SDK PCM"]
fn published_vst3_eq_dense_gain_matches_direct_sdk_for_each_partition() {
    let catalog = catalog();
    let render = render_contract();
    let mut instance = create_effect(&catalog, render);
    let gain_id = instance
        .parameters
        .iter()
        .find(|(_, parameter)| parameter.ui.display_name.as_deref() == Some("Output Gain"))
        .expect("published Output Gain lane")
        .0
        .clone();
    // Reserve the same dense lane as a Timeline author before supplying the
    // explicit DSP batch below.
    let mut curve = ExactAutomationCurve::new(gain_id.clone(), gain_at(0)).unwrap();
    curve
        .paste_keyframes(&[
            ExactAutomationKeyframe::linear(TimelineTime::ZERO, gain_at(0)),
            ExactAutomationKeyframe::linear(
                TimelineTime::new(1, i64::from(render.sample_rate)).unwrap(),
                gain_at(1),
            ),
        ])
        .unwrap();
    instance.set_parameter_automation(curve).unwrap();
    let spec = catalog
        .resolve(AudioProcessorPrepareRequest::new(
            AudioProcessorOccurrence {
                instance_id: instance.id,
                owner: AudioProcessorOccurrenceOwner::Output(ProgramOutputId::new()),
                insertion: AudioProcessorInsertionPoint::PreFader,
            },
            &instance.definition,
            &instance.parameters,
            instance.opaque_state.as_ref().map(AsRef::as_ref),
            render,
        ))
        .unwrap();
    assert!(spec.auxiliary_inputs.buses.is_empty());
    let ids = spec.parameter_ids.clone();
    let gain = ids.iter().position(|id| *id == gain_id).expect("published Output Gain lane");
    let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();

    for (label, partition) in PARTITIONS {
        let expected = oracle_pcm(&format!("{label}.f32le"));
        let mut processor = factory.create(None).unwrap();
        processor.enter_state(0).unwrap();

        let rate = AudioSampleRate::new(render.sample_rate).unwrap();
        let mut ranges = vec![0..0; ids.len()];
        let mut start = 0;
        for requested in partition.iter().cycle() {
            if start == FRAMES {
                break;
            }
            let frames = (*requested).min(FRAMES - start);
            let input = (start..start + frames).flat_map(|sample| [input_sample(sample as i64); 2]);
            let mut audio = TestAudioIo { main: input.collect(), auxiliary: Vec::new() };
            let events: Vec<_> = (0..frames)
                .map(|offset| AudioParameterEvent {
                    sample_offset: offset as u32,
                    value: gain_at(start + offset),
                })
                .collect();
            ranges[gain] = 0..frames;
            let start_sample = start as i64;
            let context = AudioProcessorProcessContext::new(
                AudioRenderRequest { transport_activity: None, start_sample, frames },
                rate,
                render.channel_layout,
                render.processing_mode,
                AudioKernelBackend::ScalarReference,
            );
            processor
                .process(
                    context,
                    &mut audio,
                    AudioParameterEventBatch::new(start_sample, frames, &ids, &ranges, &events),
                )
                .unwrap();
            for (offset, frame) in audio.main.chunks_exact(2).enumerate() {
                assert_eq!(
                    frame,
                    [expected[start + offset]; 2],
                    "{label} sample {}",
                    start + offset
                );
            }
            start += frames;
        }
    }
}

#[test]
#[ignore = "requires a matching worker, 4K EQ 2 VST3 1.0.6, and aligned independent SDK PCM"]
fn published_vst3_eq_timeline_gain_matches_aligned_sdk_for_each_partition() {
    let catalog = Arc::new(catalog());
    let render = AudioRenderContract {
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        ..render_contract()
    };
    let latency: usize =
        std::fs::read_to_string(path("MONDRIAN_DUSK_EQ_DENSE_REFERENCE").join("latency.txt"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
    assert!((1..=render.public_output_lookahead_budget_frames).contains(&latency));

    let mut effect = create_effect(&catalog, render);
    let gain = effect
        .parameters
        .iter()
        .find(|(_, param)| param.ui.display_name.as_deref() == Some("Output Gain"))
        .expect("published Output Gain parameter")
        .0
        .clone();
    let mut curve = ExactAutomationCurve::new(gain, gain_at(0)).unwrap();
    let keys: Vec<_> = (0..FRAMES + latency)
        .map(|sample| {
            let time = TimelineTime::new(sample as i64, i64::from(render.sample_rate)).unwrap();
            let mut key = ExactAutomationKeyframe::linear(time, gain_at(sample));
            key.interpolation_to_next = AutomationSegmentInterpolation::Hold;
            key
        })
        .collect();
    curve.paste_keyframes(&keys).unwrap();
    effect.set_parameter_automation(curve).unwrap();
    let source = EqInput {
        asset: AssetId::new(),
        sample_rate: render.sample_rate,
    };
    let mut sequence = Sequence::new("VST3 dense automation and output alignment");
    sequence.settings.audio_channel_layout = render.channel_layout;
    sequence.settings.audio_sample_rate = render.sample_rate;
    sequence
        .add_media_audio_clip(
            sequence.audio_tracks[0].id,
            Clip::new(source.asset, TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
            AudioSourceComponentId::primary(),
        )
        .unwrap();
    sequence.audio_program.outputs[0].strip.pre_fader.processors.push(effect);
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    let grant = AudioRuntimeResourceGrant::new(1, 32 * 1024 * 1024, 16 * 1024 * 1024);

    for (label, partition) in PARTITIONS {
        let expected = oracle_pcm(&format!("aligned-{label}.f32le"));
        let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            &sequence,
            &[],
            &source,
            &resolver,
            render,
            None,
            grant,
        )
        .unwrap();
        assert_eq!(runtime.public_output_lookahead_frames(), latency);
        let installation = AudioOwnerInstallationSource::new();
        let (registration, verifier) = installation.register().unwrap();
        runtime.bind_native_owner_installation(verifier).unwrap();
        let claim = installation
            .reserve_install(&registration, None)
            .and_then(|reservation| installation.begin_commit(reservation))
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

        let mut start = 0;
        for requested in partition.iter().cycle() {
            if start == FRAMES {
                break;
            }
            let frames = (*requested).min(FRAMES - start);
            let mut pcm = vec![f32::NAN; frames * 2];
            runtime
                .render_into(
                    AudioRenderRequest {
                        transport_activity: None,
                        start_sample: start as i64,
                        frames,
                    },
                    &mut pcm,
                )
                .unwrap();
            for (offset, frame) in pcm.chunks_exact(2).enumerate() {
                assert_eq!(
                    frame,
                    [expected[start + offset]; 2],
                    "{label} aligned sample {}",
                    start + offset
                );
            }
            start += frames;
        }
        drop(runtime);
    }
}

#[derive(Clone)]
struct EqInput {
    asset: AssetId,
    sample_rate: u32,
}

impl AudioMediaResolver for EqInput {
    fn resolve(
        &self,
        asset: AssetId,
        component: AudioSourceComponentId,
        rate: u32,
    ) -> Result<ResolvedAudioSource, String> {
        assert_eq!(
            (asset, component, rate),
            (
                self.asset,
                AudioSourceComponentId::primary(),
                self.sample_rate
            )
        );
        Ok(ResolvedAudioSource::new(
            AudioChannelLayout::Stereo,
            Arc::new(self.clone()),
        ))
    }
}

impl AudioDecodedSource for EqInput {
    fn read_interleaved(
        &self,
        start: i64,
        frames: usize,
        pcm: &mut [f32],
        cancellation: &ExecutionCancellationToken,
    ) -> Result<(), String> {
        assert!(!cancellation.is_canceled());
        assert_eq!(pcm.len(), frames * 2);
        for (offset, frame) in pcm.chunks_exact_mut(2).enumerate() {
            let sample = start + offset as i64;
            if (0..i64::from(self.sample_rate)).contains(&sample) {
                frame.fill(input_sample(sample));
            }
        }
        Ok(())
    }
}

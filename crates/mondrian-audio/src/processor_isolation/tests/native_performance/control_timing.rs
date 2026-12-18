//! Compare the control exchanges made by a direct adapter and an installed Runtime.

use super::*;
use crate::processor_isolation::supervisor::wire_timing::{self, Exchange, Exchanges};
use crate::{
    AudioContinuityEpoch, AudioDecodedSource, AudioMediaResolver, AudioProgramRuntime,
    AudioRuntimeResourceGrant, AudioStateEntry, IsolatedAudioProcessorResolver,
    ResolvedAudioSource,
};
use mondrian_core::{
    AssetId, AudioOwnerInstallationSource, AudioSourceComponentId, ExecutionCancellationToken,
    TimelineTime,
};
use mondrian_timeline::audio::{
    AudioChannelStripOutputPort, AudioProcessorSidechainRoute, AudioRouteSource,
};
use mondrian_timeline::{Clip, Sequence};
use std::sync::Arc;
use std::time::Duration;

#[test]
#[ignore = "optimized harness and current Product worker with owned CLAP/VST3 sidechain fixtures"]
fn native_short_block_control_timing() {
    control_timing(
        AudioProcessingMode::Realtime,
        PartitionPattern::Uneven,
        [64, 128],
    );
}

#[test]
#[ignore = "optimized harness and current Product worker with owned CLAP/VST3 sidechain fixtures"]
fn native_fixed_offline_control_timing() {
    control_timing(
        AudioProcessingMode::Offline,
        PartitionPattern::Fixed,
        [128, 512],
    );
}

fn timing_contract(mode: AudioProcessingMode, maximum: usize) -> AudioRenderContract {
    AudioRenderContract {
        sample_rate: SAMPLE_RATE,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: maximum,
        processing_mode: mode,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames: 4096,
        compensation_delay_scratch_budget_bytes: 1024 * 1024,
    }
}

fn control_timing(mode: AudioProcessingMode, pattern: PartitionPattern, maxima: [usize; 2]) {
    if cfg!(debug_assertions) {
        panic!("use an optimized timing harness");
    }
    let clap = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(
            required_path("MONDRIAN_CLAP_TEST_HELPER"),
            [required_path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
        )
        .unwrap(),
    );
    let vst3 = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(
            required_path("MONDRIAN_VST3_TEST_HELPER"),
            [required_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")],
        )
        .unwrap(),
    );
    assert_eq!(clap.descriptors().len(), 1);
    assert_eq!(vst3.descriptors().len(), 1);

    for format in [NativeFormat::Clap, NativeFormat::Vst3] {
        for maximum in maxima {
            // Fixed blocks compare the same warmup and measured sample ranges.
            // Uneven realtime windows retain their original callback counts.
            let repeats = match pattern {
                PartitionPattern::Fixed => {
                    let largest = *maxima.iter().max().unwrap();
                    assert_eq!(largest % maximum, 0);
                    largest / maximum
                }
                PartitionPattern::Uneven => 1,
            };
            let render = timing_contract(mode, maximum);
            let (mut instance, specs): (_, Arc<dyn IsolatedAudioProcessorSpecResolver>) =
                match format {
                    NativeFormat::Clap => {
                        let mut state = vec![3];
                        state.extend_from_slice(&0.5_f32.to_le_bytes());
                        (
                            clap.create_instance(
                                "org.mondrian.fixture.sidechain",
                                render,
                                Some(state),
                            )
                            .unwrap(),
                            clap.clone(),
                        )
                    }
                    NativeFormat::Vst3 => (
                        vst3.create_instance(
                            &vst3.descriptors()[0].class_id,
                            render,
                            Some(vst3_snapshot()),
                        )
                        .unwrap(),
                        vst3.clone(),
                    ),
                };
            instance.parameters.clear();

            let mut sequence = Sequence::new("native short-block control timing");
            sequence.settings.audio_channel_layout = render.channel_layout;
            sequence.settings.audio_sample_rate = render.sample_rate;
            let output = sequence.audio_program.outputs[0].id;
            let spec = specs
                .resolve(AudioProcessorPrepareRequest::new(
                    AudioProcessorOccurrence {
                        instance_id: instance.id,
                        owner: AudioProcessorOccurrenceOwner::Output(output),
                        insertion: AudioProcessorInsertionPoint::PreFader,
                    },
                    &instance.definition,
                    &instance.parameters,
                    instance.opaque_state.as_ref().map(AsRef::as_ref),
                    render,
                ))
                .unwrap();
            let (delay, gain) = expected_delay_and_gain(format, mode);
            assert_eq!(
                spec.plugin_execution_contract.algorithmic_latency_frames(),
                delay
            );
            let keys = expected_input_keys(format);
            assert_eq!(
                spec.auxiliary_inputs.buses.iter().map(|bus| &bus.bus_key).collect::<Vec<_>>(),
                keys.iter().collect::<Vec<_>>(),
            );
            let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
            let mut processor = factory.create(None).unwrap();
            processor.enter_state(0).unwrap();
            let mut io = PerfIo::new(maximum, &keys);
            let direct = observe_windows(maximum, pattern, repeats, |start, frames| {
                io.fill(start, frames);
                let (result, elapsed, exchanges) = wire_timing::measure(|| {
                    callback(
                        processor.as_mut(),
                        render.processing_mode,
                        start as i64,
                        frames,
                        &mut io,
                    )
                });
                result.unwrap();
                assert_eq!(
                    io.mismatches(start, delay, gain),
                    0,
                    "direct delayed PCM at {start}"
                );
                (elapsed, exchanges)
            });
            drop(processor);
            assert!(direct.iter().all(|sample| {
                sample.exchanges.pending.count == 1
                    && sample.exchanges.observations.count == 0
                    && sample.exchanges.process.count == 1
            }));
            report(format, mode, "direct", maximum, &direct);

            let processor_id = instance.id;
            sequence.audio_program.outputs[0].strip.pre_fader.processors.push(instance);
            let main = sequence.audio_tracks[0].id;
            let tracks = [main, sequence.add_audio_track(), sequence.add_audio_track()];
            let assets = tracks.map(|_| AssetId::new());
            // Keep the final compensated pull inside all three authored clips.
            let source_frames = (WARMUP_CALLBACKS + MEASURED_CALLBACKS) * repeats * maximum + delay;
            let duration = TimelineTime::new(source_frames as i64, i64::from(SAMPLE_RATE)).unwrap();
            for (track, asset) in tracks.into_iter().zip(assets) {
                sequence
                    .add_media_audio_clip(
                        track,
                        Clip::new(asset, TimelineTime::ZERO, duration).unwrap(),
                        AudioSourceComponentId::primary(),
                    )
                    .unwrap();
            }
            sequence.audio_program.routes.retain(|route| {
                matches!(route.source, AudioRouteSource::Track { track_id, .. } if track_id == main)
            });
            for (track, key) in tracks[1..].iter().zip(keys) {
                sequence.audio_program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
                    AudioRouteSource::Track {
                        track_id: *track,
                        port: AudioChannelStripOutputPort::PostMute,
                    },
                    processor_id,
                    key,
                ));
            }
            let resolver = IsolatedAudioProcessorResolver::new(specs);
            let runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
                &sequence,
                &[],
                &Media(assets),
                &resolver,
                render,
                Some(output),
                AudioRuntimeResourceGrant::new(1, 32 * 1024 * 1024, 16 * 1024 * 1024),
            )
            .unwrap();
            assert_eq!(runtime.public_output_lookahead_frames(), delay);
            let installed = observe_installed(runtime, maximum, pattern, repeats, |start, pcm| {
                for (offset, pair) in pcm.chunks_exact(CHANNELS).enumerate() {
                    let expected = expected_left(start + offset, 0, gain);
                    assert_eq!(
                        pair,
                        [expected, -expected * 0.5],
                        "PDC-aligned PCM at {}",
                        start + offset
                    );
                }
            });
            report(format, mode, "installed_runtime", maximum, &installed);
        }
    }
}

fn observe_installed(
    mut runtime: AudioProgramRuntime,
    maximum: usize,
    pattern: PartitionPattern,
    repeats: usize,
    mut check_pcm: impl FnMut(usize, &[f32]),
) -> Vec<Window> {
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
    runtime.install_native_owner_bindings(&claim, &cancel).unwrap();
    runtime.validate_native_author_source_closed(&cancel).unwrap();
    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(1),
            start_sample: 0,
        })
        .unwrap();
    let mut pcm = vec![0.0; maximum * CHANNELS];
    let installed = observe_windows(maximum, pattern, repeats, |start, frames| {
        let pcm = &mut pcm[..frames * CHANNELS];
        let request = AudioRenderRequest {
            transport_activity: None,
            start_sample: start as i64,
            frames,
        };
        let (result, elapsed, exchanges) =
            wire_timing::measure(|| runtime.render_into(request, pcm));
        result.unwrap();
        check_pcm(start, pcm);
        (elapsed, exchanges)
    });
    drop(runtime);
    assert!(installed.iter().all(|sample| {
        sample.exchanges.pending.count == 0
            && sample.exchanges.observations.count != 0
            && sample.exchanges.process.count != 0
    }));
    installed
}

#[test]
#[ignore = "requires optimized Audio, current Product worker and published 4K EQ 2 1.0.6 in both formats"]
fn published_eq_realtime_partition_timing() {
    published_eq_partitions(&[1]);
}

#[test]
#[ignore = "requires optimized Audio, current Product worker and published 4K EQ 2 1.0.6 in both formats"]
fn published_eq_chain_partition_timing() {
    published_eq_partitions(&[1, 2, 4]);
}

fn published_eq_partitions(depths: &[usize]) {
    let maximum = 64;
    let mut previous = None;
    let mut unit_latency = None;
    published_eq_chains(depths, maximum, |format, depth, build| {
        if depth == 1 {
            previous = None;
            unit_latency = None;
        }
        let samples = (WARMUP_CALLBACKS + MEASURED_CALLBACKS) * maximum;
        let mut run = |pattern, repeats, path| {
            let runtime = build();
            let render = runtime.render_contract();
            let latency = runtime.public_output_lookahead_frames();
            let one = *unit_latency.get_or_insert_with(|| {
                assert_eq!(depth, 1);
                latency
            });
            assert_eq!(latency, one * depth, "serial lookahead for {format:?}");
            let mut output = Vec::with_capacity(samples * CHANNELS);
            let windows = observe_installed(runtime, maximum, pattern, repeats, |start, pcm| {
                assert_eq!(output.len(), start * CHANNELS);
                assert!(pcm.iter().all(|x| x.is_finite()));
                output.extend_from_slice(pcm);
            });
            assert_eq!(output.len(), samples * CHANNELS);
            assert!(output.iter().any(|x| *x != 0.0));
            for window in &windows {
                assert_eq!(window.exchanges.observations.count, depth);
                assert_eq!(window.exchanges.process.count, depth);
            }
            report_partition_cycles(format, path, maximum, repeats, &windows, depth, latency);
            report(format, render.processing_mode, path, maximum, &windows);
            output
        };
        let fixed = run(PartitionPattern::Fixed, 1, "eq_fixed");
        let uneven = run(PartitionPattern::Uneven, 4, "eq_uneven");
        for (index, (left, right)) in fixed.iter().zip(uneven).enumerate() {
            assert_eq!(
                *left, right,
                "{format:?} depth {depth} interleaved sample {index}"
            );
        }
        if let Some(prior) = previous.take() {
            assert!(prior != fixed, "added stages must change PCM");
        }

        previous = Some(fixed);
    });
}

fn published_eq_chains(
    depths: &[usize],
    maximum: usize,
    mut check: impl FnMut(NativeFormat, usize, &dyn Fn() -> AudioProgramRuntime),
) {
    if cfg!(debug_assertions) {
        panic!("use the optimized timing harness");
    }
    let render = timing_contract(AudioProcessingMode::Realtime, maximum);
    let clap = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(
            required_path("MONDRIAN_CLAP_TEST_HELPER"),
            [required_path("MONDRIAN_DUSK_EQ_CLAP")],
        )
        .unwrap(),
    );
    let vst3 = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(
            required_path("MONDRIAN_VST3_TEST_HELPER"),
            [required_path("MONDRIAN_DUSK_EQ_VST3")],
        )
        .unwrap(),
    );
    let [c]: [_; 1] = clap.descriptors().try_into().expect("one CLAP descriptor");
    let [v]: [_; 1] = vst3.descriptors().try_into().expect("one VST3 descriptor");
    for (name, version) in [(&c.name, &c.version), (&v.name, &v.version)] {
        assert!(name.contains("4K EQ"));
        assert_eq!(version.as_deref(), Some("1.0.6"));
    }
    for format in [NativeFormat::Clap, NativeFormat::Vst3] {
        let specs: Arc<dyn IsolatedAudioProcessorSpecResolver> = match format {
            NativeFormat::Clap => clap.clone(),
            NativeFormat::Vst3 => vst3.clone(),
        };
        let resolver = IsolatedAudioProcessorResolver::new(specs);
        let mut sequence = Sequence::new("published EQ block partition");
        sequence.settings.audio_channel_layout = render.channel_layout;
        sequence.settings.audio_sample_rate = render.sample_rate;
        let output_id = sequence.audio_program.outputs[0].id;
        let samples = (WARMUP_CALLBACKS + MEASURED_CALLBACKS) * maximum;
        let duration = TimelineTime::new(
            (samples + render.public_output_lookahead_budget_frames) as i64,
            i64::from(SAMPLE_RATE),
        )
        .unwrap();
        let asset = AssetId::new();
        sequence
            .add_media_audio_clip(
                sequence.audio_tracks[0].id,
                Clip::new(asset, TimelineTime::ZERO, duration).unwrap(),
                AudioSourceComponentId::primary(),
            )
            .unwrap();
        for &depth in depths {
            // Extend the same authored strip with fresh identities. The two
            // partition arms prepare independent cold runtimes for that strip.
            let strip = &mut sequence.audio_program.outputs[0].strip.pre_fader;
            assert!(strip.processors.len() < depth);
            while strip.processors.len() < depth {
                let instance = match format {
                    NativeFormat::Clap => clap.create_instance(&c.plugin_id, render, None),
                    NativeFormat::Vst3 => vst3.create_instance(&v.class_id, render, None),
                }
                .unwrap();
                assert!(strip.processors.iter().all(|other| other.id != instance.id));
                strip.processors.push(instance);
            }

            check(format, depth, &|| {
                AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
                    &sequence,
                    &[],
                    &Media([asset]),
                    &resolver,
                    render,
                    Some(output_id),
                    AudioRuntimeResourceGrant::new(
                        depth,
                        depth * 32 * 1024 * 1024,
                        depth * 16 * 1024 * 1024,
                    ),
                )
                .unwrap()
            });
        }
    }
}

#[test]
#[ignore = "requires optimized Audio, current Product worker and published 4K EQ 2 1.0.6 in both formats"]
fn published_eq_chain_loop_timing() {
    // 80 ms at the fixture rate, matching a full playback refill.
    let chunk = SAMPLE_RATE as usize * 80 / 1000;
    published_eq_chains(&[4], chunk, |format, depth, build| {
        let run = |explicit_cuts: bool| {
            let runtime = build();
            let delay = runtime.public_output_lookahead_frames();
            let step = delay / depth;
            assert!(step > 0 && delay < chunk);
            assert_eq!(step * depth, delay);
            let mut delivery = crate::AudioProgramDeliveryRuntime::prepare_standard(
                runtime,
                AudioChannelLayout::Stereo,
            )
            .unwrap();
            let source = AudioOwnerInstallationSource::new();
            let (registration, verifier) = source.register().unwrap();
            delivery.bind_native_owner_installation(verifier).unwrap();
            let claim = source
                .begin_commit(source.reserve_install(&registration, None).unwrap())
                .unwrap()
                .commit()
                .unwrap();
            let cancel = ExecutionCancellationToken::new();
            delivery.install_native_owner_bindings(&claim, &cancel).unwrap();
            delivery.validate_native_author_source_closed(&cancel).unwrap();

            let period = 3 * chunk;
            let range = mondrian_core::AudioSampleLoop::from_timeline(
                mondrian_core::TimelineTimeRange::new(
                    TimelineTime::ZERO,
                    TimelineTime::new(period as i64, i64::from(SAMPLE_RATE)).unwrap(),
                )
                .unwrap(),
                mondrian_core::AudioSampleRate::new(SAMPLE_RATE).unwrap(),
            )
            .unwrap();
            delivery
                .enter_playback_loop_cancellable(AudioContinuityEpoch::new(1), 0, range, &cancel)
                .unwrap();
            let mut pcm = vec![0.0; 32 * period * CHANNELS];
            let mut timings = Vec::new();
            let mut calls = Vec::new();
            let mut start = 0;
            while start < pcm.len() / CHANNELS {
                // Reference arm forces a cut at every serial delay before wrap.
                let until_wrap = period - start % period;
                let frames = if explicit_cuts && until_wrap <= chunk {
                    if until_wrap > delay {
                        until_wrap - delay
                    } else {
                        step
                    }
                } else {
                    chunk
                };
                let request = AudioRenderRequest {
                    transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
                    start_sample: start as i64,
                    frames,
                };
                let output = &mut pcm[start * CHANNELS..(start + frames) * CHANNELS];
                let (result, elapsed, exchanges) = wire_timing::measure(|| {
                    delivery.render_into_cancellable(request, output, &cancel)
                });
                result.unwrap();
                assert_eq!(exchanges.observations.count, depth);
                if !explicit_cuts && until_wrap == chunk {
                    timings.push(elapsed.as_nanos());
                    calls.push(exchanges.process.count);
                }
                start += frames;
            }
            if !explicit_cuts {
                assert!(calls.iter().all(|count| *count == calls[0]));
                // One graph cut at wrap. Each delayed insert may additionally
                // split its own input once, never every other insert's input.
                assert!((depth..=3 * depth - 1).contains(&calls[0]), "{calls:?}");
                timings.sort_unstable();
                println!(
                    "MONDRIAN_LOOP_EQ={}",
                    serde_json::json!({
                        "format":format, "chunk":chunk,"period":period,"lookahead":delay,"instances":depth,
                        "process_per_wrap":calls[0],"wraps":timings.len(),"median_ns":timings[timings.len()/2],
                        "total_ns":timings.iter().sum::<u128>()
                    })
                );
            }
            assert!(pcm.iter().all(|sample| sample.is_finite()));
            assert!(pcm.iter().any(|sample| *sample != 0.0));
            pcm
        };
        let reference = run(true);
        let actual = run(false);
        for (index, (expected, sample)) in reference.iter().zip(actual).enumerate() {
            assert_eq!(*expected, sample, "{format:?} sample {index}");
        }
    });
}

// Compare the work for the same contiguous samples, including slow calls.
// Sum render time only. Test-side PCM inspection between calls is outside
// this budget, as are the device queue and physical callback scheduling.
fn report_partition_cycles(
    format: NativeFormat,
    path: &str,
    frames: usize,
    calls: usize,
    windows: &[Window],
    depth: usize,
    latency: usize,
) {
    assert_eq!(windows.len(), MEASURED_CALLBACKS * calls);
    let deadline = deadline_ns(frames);
    let mut times = Vec::with_capacity(MEASURED_CALLBACKS);
    let mut late_parts = 0;
    let mut recovered = 0;
    let mut totals = [0_u128; 4];
    let mut late_totals = [0_u128; 4];
    for cycle in windows.chunks_exact(calls) {
        assert_eq!(cycle.iter().map(|w| w.frames).sum::<usize>(), frames);
        let elapsed = cycle.iter().map(|w| w.elapsed.as_nanos()).sum::<u128>();
        times.push(elapsed);
        for window in cycle {
            for (i, ns) in window.phase_times_ns().into_iter().enumerate() {
                totals[i] += ns;
                if elapsed > deadline {
                    late_totals[i] += ns;
                }
            }
        }
        if cycle.iter().any(|w| w.elapsed.as_nanos() > deadline_ns(w.frames)) {
            late_parts += 1;
            recovered += usize::from(elapsed <= deadline);
        }
    }
    times.sort_unstable();
    println!(
        "MONDRIAN_PARTITION_CYCLES={}",
        json!({
            "format": format, "path": path, "frames": frames, "calls_per_cycle": calls,
            "instances": depth, "lookahead_frames": latency,
            "phase_order": ["pending", "observations", "process", "outside_exchange"],
            "phase_total_ns": totals, "over_budget_phase_total_ns": late_totals,
            "count": times.len(), "deadline_floor_ns": deadline,
            "cycles_with_late_call": late_parts, "within_budget_despite_late_call": recovered,
            "over_budget": times.iter().filter(|&&ns| ns > deadline).count(),
            "render_p50_p99_max_ns": [percentile(&times, 50), percentile(&times, 99), times.last().unwrap()],
        }),
    );
}

struct Media<const N: usize>([AssetId; N]);

impl<const N: usize> AudioMediaResolver for Media<N> {
    fn resolve(
        &self,
        asset: AssetId,
        _: AudioSourceComponentId,
        rate: u32,
    ) -> Result<ResolvedAudioSource, String> {
        assert_eq!(rate, SAMPLE_RATE);
        let bus = self.0.iter().position(|id| *id == asset).expect("authored source");
        Ok(ResolvedAudioSource::new(
            AudioChannelLayout::Stereo,
            Arc::new(Signal(bus)),
        ))
    }
}

struct Signal(usize);

impl AudioDecodedSource for Signal {
    fn read_interleaved(
        &self,
        start: i64,
        frames: usize,
        destination: &mut [f32],
        _: &ExecutionCancellationToken,
    ) -> Result<(), String> {
        assert_eq!(destination.len(), frames * CHANNELS);
        for (offset, pair) in destination.chunks_exact_mut(CHANNELS).enumerate() {
            let sample = start + offset as i64;
            let value = usize::try_from(sample)
                .map(|sample| source_numerator(sample, self.0) as f32 / 1024.0)
                .unwrap_or(0.0);
            pair.copy_from_slice(&[value, -value * 0.5]);
        }
        Ok(())
    }
}

struct Window {
    frames: usize,
    elapsed: Duration,
    exchanges: Exchanges,
}

impl Window {
    fn phase_times_ns(&self) -> [u128; 4] {
        let wire = self.exchanges;
        let pending = wire.pending.elapsed;
        let observations = wire.observations.elapsed;
        let process = wire.process.elapsed;
        [
            pending.as_nanos(),
            observations.as_nanos(),
            process.as_nanos(),
            (self.elapsed - (pending + observations + process)).as_nanos(),
        ]
    }
}

fn observe_windows(
    maximum: usize,
    pattern: PartitionPattern,
    repeats: usize,
    mut render: impl FnMut(usize, usize) -> (Duration, Exchanges),
) -> Vec<Window> {
    let warmup = WARMUP_CALLBACKS * repeats;
    let measured = MEASURED_CALLBACKS * repeats;
    let mut windows = Vec::with_capacity(measured);
    let mut start = 0;
    for index in 0..warmup + measured {
        let frames = pattern.frames(maximum, index);
        let (elapsed, exchanges) = render(start, frames);
        if index >= warmup {
            windows.push(Window { frames, elapsed, exchanges });
        }
        start += frames;
    }
    windows
}

fn report(
    format: NativeFormat,
    mode: AudioProcessingMode,
    path: &str,
    maximum: usize,
    windows: &[Window],
) {
    let sizes: std::collections::BTreeSet<_> = windows.iter().map(|window| window.frames).collect();
    for frames in sizes {
        let windows: Vec<_> = windows.iter().filter(|window| window.frames == frames).collect();
        let distribution = |duration: fn(&Window) -> Duration| {
            let mut sorted: Vec<_> =
                windows.iter().map(|window| duration(window).as_nanos()).collect();
            sorted.sort_unstable();
            [percentile(&sorted, 50), percentile(&sorted, 99)]
        };
        let exchange = |get: fn(&Exchanges) -> Exchange| {
            let mut times = Vec::with_capacity(windows.len());
            let mut counts = Vec::with_capacity(windows.len());
            for window in &windows {
                let sample = get(&window.exchanges);
                times.push(sample.elapsed.as_nanos());
                counts.push(sample.count);
            }
            times.sort_unstable();
            json!({
                "min_max_count": [counts.iter().min().unwrap(), counts.iter().max().unwrap()],
                "total_ns": times.iter().sum::<u128>(),
                "p50_p99_ns": [percentile(&times, 50), percentile(&times, 99)],
            })
        };
        let deadline = deadline_ns(frames);
        let missed: Vec<_> =
            windows.iter().filter(|window| window.elapsed.as_nanos() > deadline).collect();
        let phase_medians = std::array::from_fn::<_, 4, _>(|phase| {
            let mut sorted: Vec<_> =
                windows.iter().map(|window| window.phase_times_ns()[phase]).collect();
            sorted.sort_unstable();
            percentile(&sorted, 50)
        });
        // Compare phases within the same late window. Replacing one phase
        // with its local median may make the same window fit. Counts can
        // overlap and do not identify the cause of a slow exchange.
        let mut fits_with_median = [0; 4];
        for window in &missed {
            let times = window.phase_times_ns();
            for phase in 0..times.len() {
                if window.elapsed.as_nanos() - times[phase] + phase_medians[phase] <= deadline {
                    fits_with_median[phase] += 1;
                }
            }
        }
        println!(
            "MONDRIAN_CONTROL_TIMING={}",
            json!({
                "format": format, "path": path, "max_block_frames": maximum, "frames": frames,
                "mode": if mode == AudioProcessingMode::Realtime { "realtime" } else { "offline" },
                "count": windows.len(), "deadline_floor_ns": deadline,
                "deadline_misses": missed.len(),
                "late_windows": {
                    "phase_order": ["pending", "observations", "process", "outside_exchange"],
                    "fits_with_phase_median": fits_with_median,
                    "worst_phase_times_ns": missed.iter()
                        .max_by_key(|window| window.elapsed)
                        .map(|window| window.phase_times_ns()),
                },
                "whole_p50_p99_ns": distribution(|window| window.elapsed),
                "whole_total_ns": windows.iter().map(|window| window.elapsed.as_nanos()).sum::<u128>(),
                "outside_exchange_p50_p99_ns": distribution(|window| {
                    let wire = window.exchanges;
                    window.elapsed - (wire.pending.elapsed + wire.observations.elapsed + wire.process.elapsed)
                }),
                "pending": exchange(|wire| wire.pending),
                "observations": exchange(|wire| wire.observations),
                "process": exchange(|wire| wire.process),
            }),
        );
    }
}

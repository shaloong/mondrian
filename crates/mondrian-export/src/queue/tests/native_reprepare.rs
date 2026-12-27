//! Actual immutable queue -> native DSP -> validated/published PCM24 MOV.
//! Owned finite controls; no third-party, realtime or other-platform claim.

use super::native_transport_output::{decode_output_pcm, write_source_with_samples};
use super::*;
use mondrian_audio::{
    AudioProcessorResolver, DiscoveredClapAudioProcessorSpecResolver,
    DiscoveredVst3AudioProcessorSpecResolver, IsolatedAudioProcessorResolver,
};
use mondrian_timeline::audio::{
    AudioChannelStrip, AudioChannelStripOutputPort, AudioProcessorOutputPort,
    AudioProcessorSidechainRoute, AudioProgramOutput, AudioRoute, AudioRouteDestination,
    AudioRouteSource, ProgramOutputMainSource,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
    Primary,
    Stems,
    TightStems,
}

#[test]
#[ignore = "current Product, owned CLAP mode19, FFmpeg libx264/PCM24; full primary-output queue"]
fn production_queue_clap_input_width_reprepare_publishes_complete_stereo_pcm() {
    qualify(19, true, Output::Primary);
}

#[test]
#[ignore = "current Product, owned CLAP mode20, FFmpeg libx264/PCM24; full primary-output queue"]
fn production_queue_clap_reverse_input_width_reprepare_publishes_complete_mono_detector_pcm() {
    qualify(20, true, Output::Primary);
}

#[test]
#[ignore = "owned CLAP mode22 restarts on every activation before publication"]
fn production_queue_clap_repeated_first_window_restart_refuses_publication() {
    qualify(22, true, Output::Primary);
}

#[test]
#[ignore = "current Product, owned CLAP mode21, FFmpeg libx264/PCM24; four successive installs"]
fn production_queue_clap_repeated_width_reprepare_preserves_every_published_sample() {
    qualify(21, true, Output::Primary);
}

#[test]
#[ignore = "normal Product, owned CLAP mode32, FFmpeg libx264/PCM24; actual auxiliary output width changes"]
fn production_queue_clap_repeated_output_width_reprepare_publishes_every_sample() {
    qualify(32, true, Output::Primary);
}

#[test]
#[ignore = "normal Product, owned CLAP mode34, FFmpeg PCM24; auxiliary insert/remove with original route by ID"]
fn production_queue_clap_output_topology_reprepare_publishes_two_stems() {
    qualify(34, true, Output::Stems);
}

#[test]
#[ignore = "normal Product and owned CLAP mode37; auxiliary input topology and sidechain PCM"]
fn production_queue_clap_input_topology_reprepare_publishes_two_stems() {
    qualify(37, true, Output::Stems);
}

#[test]
#[ignore = "normal Product and owned CLAP mode41; inactive HostAudioPorts LIST callback"]
fn production_queue_clap_input_rescan_preserves_two_stems() {
    qualify(41, true, Output::Stems);
}

#[test]
#[ignore = "normal Product and owned CLAP mode46; inactive FLAGS and IN_PLACE_PAIR rescan"]
fn production_queue_clap_buffer_hint_rescan_preserves_two_stems() {
    qualify(46, true, Output::Stems);
}

#[test]
#[ignore = "normal Product and owned CLAP mode48; inactive FLAGS rescan removes Main input role"]
fn production_queue_clap_main_role_rescan_refuses_publication() {
    qualify(48, true, Output::Primary);
}

#[test]
#[ignore = "normal Product and owned CLAP mode39; stops when the sidechain target disappears"]
fn production_queue_clap_removed_routed_input_refuses_publication() {
    qualify(39, true, Output::Primary);
}

#[test]
#[ignore = "normal Product and owned CLAP mode36; stops when the original route loses its auxiliary port"]
fn production_queue_clap_removed_routed_output_refuses_publication() {
    qualify(36, true, Output::Primary);
}

#[test]
#[ignore = "current Product, owned CLAP mode7, FFmpeg libx264/PCM24; latency3-to7 and full output"]
fn production_queue_clap_latency_reprepare_preserves_complete_pdc_pcm() {
    qualify(7, true, Output::Primary);
}

#[test]
#[ignore = "current Product, owned CLAP mode8; new restart during capture must fail without publication"]
fn production_queue_clap_new_restart_during_capture_refuses_partial_publication() {
    qualify(8, true, Output::Primary);
}

#[test]
#[ignore = "current Product, owned VST3 mode5/6, FFmpeg libx264/PCM24; actual startup/priming restart"]
fn production_queue_vst3_priming_reprepare_preserves_complete_pdc_pcm() {
    qualify(5, false, Output::Primary);
}

#[test]
#[ignore = "current Product, VST3 sidechain fixture and FFmpeg PCM24"]
fn production_queue_vst3_first_process_latency_notice_preserves_complete_pcm() {
    // Replacing the component repeats its first-process notification forever.
    qualify(31, false, Output::Stems);
}

#[test]
#[ignore = "current Product and VST3 cold-state sidechain notification; two complete PDC stems"]
fn production_queue_vst3_cold_state_notice_publishes_two_stems() {
    qualify(19, false, Output::Stems);
}

#[test]
#[ignore = "current Product and VST3 sidechain with negotiable I/O restart; two complete PDC stems"]
fn production_queue_vst3_io_restart_preserves_the_stereo_routes() {
    qualify(14, false, Output::Stems);
}

#[test]
#[ignore = "current Product and VST3 AUX width restart, FFmpeg PCM24"]
fn production_queue_vst3_io_restart_replaces_aux_width_and_publishes_two_stems() {
    qualify(21, false, Output::Stems);
}

#[test]
#[ignore = "current Product and VST3 mode24, FFmpeg PCM24"]
fn production_queue_vst3_io_restart_widens_aux_input_and_output_in_mono_session() {
    qualify(24, false, Output::Stems);
}

#[test]
#[ignore = "current Product and VST3 sidechain with incompatible I/O restart"]
fn production_queue_vst3_io_restart_refuses_incompatible_routes() {
    qualify(15, false, Output::Stems);
}

#[test]
#[ignore = "current Product, owned CLAP mode19, scoped process TEMP; two complete native stems"]
fn production_queue_clap_input_width_reprepare_publishes_two_stems() {
    qualify(19, true, Output::Stems);
}

#[test]
#[ignore = "current Product and owned CLAP mode20; two complete reverse-width stems"]
fn production_queue_clap_reverse_width_reprepare_publishes_two_stems() {
    qualify(20, true, Output::Stems);
}

#[test]
#[ignore = "current Product and owned CLAP mode21; four installs in each of two stems"]
fn production_queue_clap_repeated_width_reprepare_publishes_two_stems() {
    qualify(21, true, Output::Stems);
}

#[test]
#[ignore = "normal Product and owned CLAP mode32; forward and reverse output width changes in two routed stems"]
fn production_queue_clap_output_width_reprepare_publishes_two_stems() {
    qualify(32, true, Output::Stems);
}

#[test]
#[ignore = "normal Product and owned CLAP mode32; output-width overlap does not fit the original stem grant"]
fn production_queue_clap_output_width_refusal_leaves_no_stems() {
    qualify(32, true, Output::TightStems);
}

#[test]
#[ignore = "current Product and owned CLAP mode7; latency3-to7 in two stems"]
fn production_queue_clap_latency_reprepare_publishes_two_stems() {
    qualify(7, true, Output::Stems);
}

#[test]
#[ignore = "current Product and owned VST3 mode5/6; two complete PDC stems"]
fn production_queue_vst3_priming_reprepare_publishes_two_stems() {
    qualify(5, false, Output::Stems);
}

#[test]
#[ignore = "current Product and owned CLAP mode8; failed capture retires both partial stems"]
fn production_queue_clap_stem_capture_failure_releases_partial_pcm() {
    qualify(8, true, Output::Stems);
}

#[test]
#[ignore = "current Product and CLAP mode19; cold-fit job grant refuses dynamic overlap before publication"]
fn production_queue_clap_tight_stem_grants_refuse_reprepare_overlap() {
    qualify(19, true, Output::TightStems);
}

fn input_sample(frame: usize) -> [f32; 2] {
    [
        (64 + frame % 65_521) as f32 / 262_144.0,
        -((32 + frame % 65_519) as f32 / 262_144.0),
    ]
}

const RATE: u32 = 48_000;

fn qualify(mode: u8, clap: bool, output_kind: Output) {
    assert!(ffmpeg_is_available_for_test());
    let stems = output_kind != Output::Primary;
    let removed_port = match (clap, mode) {
        (true, 36) => Some("native restart removed routed processor output clap.audio-output.11"),
        (true, 39) => Some("native restart removed routed processor input clap.audio-input.11"),
        _ => None,
    };
    let incompatible_routes = matches!((clap, mode), (true, 48) | (false, 15));
    let restart_loop = clap && mode == 22;
    let expects_failure = output_kind == Output::TightStems
        || restart_loop
        || (clap && mode == 8)
        || removed_port.is_some()
        || incompatible_routes;
    let vst3_widening = !clap && mode == 24;
    let auxiliary_output_key = if vst3_widening {
        Some("vst3.audio-output.1")
    } else if clap && matches!(mode, 32 | 34 | 36) {
        Some("clap.audio-output.11")
    } else {
        None
    };
    let auxiliary_output_restart = auxiliary_output_key.is_some();
    let render = AudioRenderContract {
        channel_layout: if vst3_widening {
            AudioChannelLayout::Mono
        } else {
            AudioChannelLayout::Stereo
        },
        ..reference_plugin_export_contract()
    };
    let sidechain_key = if clap && !auxiliary_output_restart {
        Some("clap.audio-input.11")
    } else if !clap && matches!(mode, 21 | 24) {
        Some("vst3.audio-input.1")
    } else {
        None
    };
    let temporary = PathBuf::from(
        std::env::var_os("MONDRIAN_EXPORT_TEST_TEMP_ROOT")
            .expect("dedicated process TEMP supplied by the supervised native gate"),
    );
    assert_eq!(
        std::env::temp_dir().canonicalize().unwrap(),
        temporary.canonicalize().unwrap()
    );
    let native_path = |name| PathBuf::from(std::env::var_os(name).unwrap());
    let (resolver, mut instance, mut second): (Arc<dyn AudioProcessorResolver>, _, _) = if clap {
        let catalog = Arc::new(
            DiscoveredClapAudioProcessorSpecResolver::discover(
                native_path("MONDRIAN_CLAP_TEST_HELPER"),
                [native_path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
            )
            .unwrap(),
        );
        let mut state = vec![mode];
        state.extend_from_slice(&0.5_f32.to_le_bytes());
        if matches!(mode, 7 | 8) {
            state.push(0);
        } else if matches!(mode, 19..=21 | 32 | 34 | 37 | 41 | 46) {
            // Request midway through the second window of each activation.
            // An immediate request on every first window must fail (mode 22).
            let chunk = export_audio_chunk_frames(RATE) as u32;
            state.extend_from_slice(&(chunk + chunk / 2).to_le_bytes());
        }
        let instance = catalog
            .create_instance(
                "org.mondrian.fixture.sidechain",
                render,
                Some(state.clone()),
            )
            .unwrap();
        let second = if stems && !auxiliary_output_restart {
            state[1..5].copy_from_slice(&0.25_f32.to_le_bytes());
            Some(
                catalog
                    .create_instance("org.mondrian.fixture.sidechain", render, Some(state))
                    .unwrap(),
            )
        } else {
            None
        };
        (
            Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
            instance,
            second,
        )
    } else {
        let catalog = Arc::new(
            DiscoveredVst3AudioProcessorSpecResolver::discover(
                native_path("MONDRIAN_VST3_TEST_HELPER"),
                [native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")],
            )
            .unwrap(),
        );
        let mut state = b"MSS1".to_vec();
        state.extend_from_slice(&1_u32.to_le_bytes());
        state.extend_from_slice(&0.5_f64.to_le_bytes());
        state.extend_from_slice(&u32::from(mode).to_le_bytes());
        let instance = catalog
            .create_instance(
                &catalog.descriptors()[0].class_id,
                render,
                Some(state.clone()),
            )
            .unwrap();
        let second = if stems && !auxiliary_output_restart {
            state[8..16].copy_from_slice(&0.25_f64.to_le_bytes());
            Some(
                catalog
                    .create_instance(&catalog.descriptors()[0].class_id, render, Some(state))
                    .unwrap(),
            )
        } else {
            None
        };
        (
            Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
            instance,
            second,
        )
    };
    instance.parameters.clear();
    if let Some(second) = &mut second {
        second.parameters.clear();
    }
    let instance_id = instance.id;
    let queue = RenderQueue::new_with_audio_processor_resolver(Arc::clone(&resolver));
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.wav");
    // Four changes need nine windows. Refusal cases stop at the first
    // attempted install and keep the original one-second input.
    let seconds = if !expects_failure && clap && matches!(mode, 21 | 32) {
        (9 * export_audio_chunk_frames(RATE) as u32).div_ceil(RATE)
    } else {
        1
    };
    let frames = (RATE * seconds) as usize;
    let duration = TimelineTime::new(i64::from(seconds), 1).unwrap();
    write_source_with_samples(&source, RATE, seconds, |frame| {
        let sample = input_sample(frame);
        if vst3_widening {
            [sample[0]; 2]
        } else {
            sample
        }
    });
    let output = directory.path().join(if stems {
        "output.wavstems"
    } else {
        "output.mov"
    });
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut config = dummy_config(&output.to_string_lossy());
        config.timeline.sequence.settings.frame_rate = Rational::FPS_25;
        config.timeline.sequence.settings.audio_sample_rate = RATE;
        config.timeline.sequence.settings.audio_channel_layout = render.channel_layout;
        config.timeline.range = TimelineExportRange::WorkArea {
            start_frame: 0,
            end_frame_exclusive: i64::from(seconds) * Rational::FPS_25.num,
        };
        let asset = AssetId::new();
        let component = AudioSourceComponentId::primary();
        let track = config.timeline.sequence.audio_tracks[0].id;
        config
            .timeline
            .sequence
            .add_media_audio_clip(
                track,
                Clip::new(asset, TimelineTime::ZERO, duration).unwrap(),
                component,
            )
            .unwrap();
        let sidechain_track = if vst3_widening {
            let sequence = &mut config.timeline.sequence;
            let detector = sequence.add_audio_track();
            sequence
                .add_media_audio_clip(
                    detector,
                    Clip::new(asset, TimelineTime::ZERO, duration).unwrap(),
                    component,
                )
                .unwrap();
            detector
        } else {
            track
        };
        let program = &mut config.timeline.sequence.audio_program;
        if let Some(auxiliary_output_key) = auxiliary_output_key {
            program
                .track_channels
                .get_mut(&track)
                .unwrap()
                .strip
                .pre_fader
                .processors
                .push(instance);
            program.routes.clear();
            program.routes.push(AudioRoute::new(
                AudioRouteSource::ProcessorOutput {
                    processor_id: instance_id,
                    port: AudioProcessorOutputPort::Auxiliary {
                        bus_key: auxiliary_output_key.into(),
                    },
                },
                AudioRouteDestination::Output(program.outputs[0].id),
            ));
        } else {
            program.outputs[0].strip.pre_fader.processors.push(instance);
        }
        if let Some(sidechain_key) = sidechain_key {
            config.timeline.sequence.audio_program.sidechain_routes.push(
                AudioProcessorSidechainRoute::new(
                    AudioRouteSource::Track {
                        track_id: sidechain_track,
                        port: AudioChannelStripOutputPort::PostMute,
                    },
                    instance_id,
                    sidechain_key,
                ),
            );
        }
        let program = &mut config.timeline.sequence.audio_program;
        let mut output_ids = vec![program.outputs[0].id];
        if stems && auxiliary_output_restart {
            let id = mondrian_core::ProgramOutputId::new();
            output_ids.push(id);
            program.outputs.push(AudioProgramOutput {
                id,
                name: "Auxiliary half level".into(),
                main_source: ProgramOutputMainSource::RoutedInputs,
                strip: AudioChannelStrip::default(),
            });
            // Both immutable output closures share the authored port identity.
            // Their independent delivery owners must preserve each route level.
            let mut route = AudioRoute::new(
                program.routes[0].source.clone(),
                AudioRouteDestination::Output(id),
            );
            route.gain_db = 20.0 * 0.5_f64.log10();
            program.routes.push(route);
        }
        if let Some(second) = second {
            let id = mondrian_core::ProgramOutputId::new();
            output_ids.push(id);
            let instance_id = second.id;
            let mut strip = AudioChannelStrip::default();
            strip.pre_fader.processors.push(second);
            config.timeline.sequence.audio_program.outputs.push(AudioProgramOutput {
                id,
                name: "Second independent native stem".into(),
                main_source: ProgramOutputMainSource::RoutedInputs,
                strip,
            });
            config.timeline.sequence.audio_program.routes.push(AudioRoute::new(
                AudioRouteSource::Track {
                    track_id: track,
                    port: AudioChannelStripOutputPort::PostMute,
                },
                AudioRouteDestination::Output(id),
            ));
            if let Some(sidechain_key) = sidechain_key {
                config.timeline.sequence.audio_program.sidechain_routes.push(
                    AudioProcessorSidechainRoute::new(
                        AudioRouteSource::Track {
                            track_id: track,
                            port: AudioChannelStripOutputPort::PostMute,
                        },
                        instance_id,
                        sidechain_key,
                    ),
                );
            }
        }
        let mut dependency = test_media_dependency(
            source.clone(),
            None,
            AssetMediaInterpretation::default(),
            None,
        );
        dependency.audio_components.insert(
            component,
            mondrian_media::AudioSourceSelection::new(
                0,
                mondrian_media::info::ChannelLayout::Stereo,
                MediaFileFingerprint::capture(&source),
            ),
        );
        config.timeline.media.insert(asset, dependency);
        if stems {
            config.preset = crate::preset::ExportPreset::audio_stems_pcm24();
        } else {
            config.preset = crate::preset::ExportPreset::h264_aac_sdr_1080p();
            config.preset.resolution = Some(crate::preset::Resolution { width: 16, height: 16 });
            let crate::preset::ExportArtifactEncoding::MediaFile(encoding) =
                &mut config.preset.artifact
            else {
                unreachable!()
            };
            encoding.container = crate::preset::Container::Mov;
            encoding.audio = crate::preset::AudioCodecConfig::Pcm { bit_depth: 24 };
        }
        if output_kind == Output::TightStems {
            // Use the actual media-cache configuration and frozen audio closure,
            // then leave each Root1MiB above its cold residency. This admits old
            // PCM but cannot fund the native planes/maps/Session overlap.
            refresh_test_execution_snapshot_with_audio_selection(
                &mut config.timeline,
                crate::preset::ExportAudioProgramSelection::All,
            );
            let prepared = config.timeline.prepared_execution().unwrap().audio().unwrap();
            assert_eq!(prepared.outputs().count(), 2);
            let range = compute_timeline_render_range(&config.timeline).unwrap();
            let mut policy = service::ExportExecutionResourcePolicy::default();
            let mut events = |_| {};
            let mut owner = ExportAudioSourceOwner::new(policy.audio_source_cache, &mut events);
            let cache = owner.cache(RATE).unwrap();
            let mut fixed = 0_usize;
            for output in prepared.outputs() {
                let delivery = prepare_timeline_audio_delivery(
                    &config.timeline,
                    output,
                    range,
                    RATE,
                    AudioChannelLayout::Stereo,
                    &cache,
                    policy.audio_runtime_grant,
                    resolver.as_ref(),
                    None,
                )
                .unwrap();
                fixed =
                    fixed.checked_add(delivery.resource_footprint().fixed_resident_bytes).unwrap();
            }
            drop(cache);
            assert!(owner
                .shutdown_until(Instant::now() + Duration::from_secs(2))
                .unwrap()
                .all_resources_released());
            policy.audio_runtime_grant.max_fixed_resident_bytes =
                fixed.checked_add(2 * 1024 * 1024).unwrap();
            queue.set_resource_policy(policy);
        }
        let id = queue.enqueue(RenderJob::new(config)).expect("admit actual immutable job");
        assert!(
            wait_until(30_000, || queue
                .list_jobs()
                .iter()
                .any(|job| job.id == id && job.status.is_terminal())),
            "original job deadline"
        );
        let job = queue.list_jobs().into_iter().find(|job| job.id == id).unwrap();
        if expects_failure {
            let JobStatus::Failed(failure) = &job.status else {
                panic!("{job:?}")
            };
            if restart_loop {
                assert!(
                    failure.detail.contains("requires reprepare (ClapRestart)"),
                    "{failure:?}"
                );
            } else {
                assert!(
                    failure.detail.contains("native export reprepare capture"),
                    "{failure:?}"
                );
            }
            if let Some(removed_port) = removed_port {
                assert!(failure.detail.contains(removed_port), "{failure:?}");
            }
            if incompatible_routes {
                assert!(failure.detail.contains("MetadataChanged"), "{failure:?}");
            }
            if output_kind == Output::TightStems {
                let first_chunk = export_audio_chunk_frames(RATE) as f32 / frames as f32;
                assert!(
                    job.progress.fraction >= stem_pcm_progress(first_chunk).fraction,
                    "cold PCM must complete before overlap refusal: {job:?}"
                );
                assert!(
                    failure.detail.contains("FixedResidentBytes overlap")
                        && failure.detail.contains("grant"),
                    "{failure:?}"
                );
            }
            assert!(
                !output.exists(),
                "failed configuration must not publish an artifact"
            );
        } else {
            assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
            if stems {
                let manifest: serde_json::Value = serde_json::from_slice(
                    &std::fs::read(output.join(crate::audio_stems::AUDIO_STEM_MANIFEST_FILE_NAME))
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(manifest["stems"].as_array().unwrap().len(), 2);
                for (index, id) in output_ids.into_iter().enumerate() {
                    assert_signal(
                        &output.join(crate::audio_stems::stem_file_name(index, id)),
                        mode,
                        clap,
                        frames,
                        if index == 0 { 1.0 } else { 0.5 },
                    );
                }
            } else {
                assert_signal(&output, mode, clap, frames, 1.0);
            }
        }
        println!(
            "clap={clap} mode{mode} actual queue terminal: {:?}",
            job.status
        );
    }));
    let closed = queue.shutdown_and_wait(Duration::from_secs(2));
    assert!(closed.all_resources_released(), "{closed:?}");
    assert!(
        closed.audio_native_children.children_registered >= if stems { 2 } else { 1 },
        "actual original native owners must have reported, not an empty observer: {closed:?}"
    );
    println!(
        "original audio native-owner closure: {:?}",
        closed.audio_native_children
    );
    assert_eq!(closed.audio_source_owners_started, 1);
    assert_eq!(closed.audio_source_owners_closed, 1);
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
    let mut names: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    let mut expected = vec![std::ffi::OsString::from("source.wav")];
    if !expects_failure {
        expected.push(std::ffi::OsString::from(if stems {
            "output.wavstems"
        } else {
            "output.mov"
        }));
    }
    expected.sort();
    assert_eq!(
        names, expected,
        "no output-directory staging artifact survives"
    );
    let leftover: Vec<_> = std::fs::read_dir(&temporary)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| {
            name.to_string_lossy().starts_with("mondrian-export-audio-")
                || name.to_string_lossy().starts_with("mondrian-export-stem-")
        })
        .collect();
    assert!(
        leftover.is_empty(),
        "job left private PCM artifacts: {leftover:?}"
    );
}

fn assert_signal(path: &Path, mode: u8, clap: bool, frames: usize, scale: f32) {
    let pcm = decode_output_pcm(path);
    if !clap && mode == 24 {
        assert_eq!(pcm.len(), frames * size_of::<f32>());
        for (frame, bytes) in pcm.chunks_exact(size_of::<f32>()).enumerate() {
            let [sample, _] = input_sample(frame);
            // The VST3 fixture requests the wider AUX bus during priming.
            // Both channels contribute from the first published sample.
            let actual = f32::from_le_bytes(bytes.try_into().unwrap());
            assert_eq!(actual, sample * 2.0 * scale, "mono stem frame {frame}");
        }
        return;
    }
    assert_eq!(
        pcm.len(),
        frames * 8,
        "all samples of the stereo deliverable"
    );
    for (frame, bytes) in pcm.chunks_exact(8).enumerate() {
        let [left, right] = input_sample(frame);
        // VST3 requests the narrower AUX bus during priming, so no PCM
        // under the old geometry may escape the unpublished window.
        let block = frame / (2 * export_audio_chunk_frames(RATE));
        let mono = match mode {
            19 if clap => block == 0,
            20 => block != 0,
            21 if clap => block % 2 == 1,
            21 => true,
            32 => block.is_multiple_of(2),
            7 | 34 | 37 | 41 | 46 => false,
            5 | 14 | 19 | 31 if !clap => false,
            _ => unreachable!(),
        };
        let expected = if !clap && mode != 21 {
            [left, right]
        } else if mode == 32 {
            if mono {
                [left - right; 2]
            } else {
                [left, right]
            }
        } else if mode == 34 {
            if block.is_multiple_of(2) {
                [left, right]
            } else {
                [right, left]
            }
        } else if matches!(mode, 37 | 41) && block % 2 == 1 {
            [3.5 * left, 3.5 * right]
        } else if mode == 46 && block % 2 == 1 {
            [1.25 * left, 1.25 * right]
        } else if mono {
            [left + 1.5 * ((left + right) * 0.5), right]
        } else {
            [2.5 * left, 2.5 * right]
        };
        let actual = [
            f32::from_le_bytes(bytes[..4].try_into().unwrap()),
            f32::from_le_bytes(bytes[4..].try_into().unwrap()),
        ];
        let expected = expected.map(|value| value * scale);
        assert_eq!(
            actual, expected,
            "mode{mode} published frame{frame} scale{scale}"
        );
    }
}

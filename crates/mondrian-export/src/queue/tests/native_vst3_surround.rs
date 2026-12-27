use super::native_transport_output::decode_output_pcm;
use super::*;
use mondrian_audio::{
    DiscoveredClapAudioProcessorSpecResolver, DiscoveredVst3AudioProcessorSpecResolver,
    IsolatedAudioProcessorResolver,
};

fn source_sample(frame: usize, channel: usize) -> f32 {
    ((frame % 257) as f32 - 128.0 + 257.0 * channel as f32) / 16_384.0
}

fn write_surround_source(
    path: &Path,
    frames: usize,
    channels: usize,
    speakers: &str,
    rate: u32,
    sample: impl Fn(usize, usize) -> f32,
) {
    let raw = path.with_extension("f32");
    let mut writer = BufWriter::new(std::fs::File::create(&raw).unwrap());
    for frame in 0..frames {
        for channel in 0..channels {
            writer.write_all(&sample(frame, channel).to_le_bytes()).unwrap();
        }
    }
    writer.into_inner().unwrap();
    let result = mondrian_media::ffmpeg_command()
        .unwrap()
        .args(["-nostdin", "-v", "error", "-xerror", "-f", "f32le", "-ar"])
        .arg(rate.to_string())
        .args(["-channel_layout", speakers, "-i"])
        .arg(&raw)
        .args(["-c:a", "pcm_f32le"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::remove_file(raw).unwrap();
}

#[test]
#[ignore = "requires current Product, owned VST3 Gain fixture and FFmpeg PCM24"]
fn production_queue_vst3_surround_preserves_speakers_in_mov_and_wav() {
    let material = |name| PathBuf::from(std::env::var_os(name).expect("native test material"));
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(
            material("MONDRIAN_VST3_TEST_HELPER"),
            [material("MONDRIAN_VST3_STATEFUL_TEST_PLUGIN")],
        )
        .unwrap(),
    );
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog.clone()));
    let gain = 0.5_f32;
    let mut state = b"MSG1".to_vec();
    state.extend_from_slice(&1_u32.to_le_bytes());
    state.extend_from_slice(&f64::from(gain).to_le_bytes());
    for (layout, speakers) in [
        (AudioChannelLayout::Front30, "3.0"),
        (AudioChannelLayout::Front31, "3.1"),
        (AudioChannelLayout::Surround51Side, "5.1(side)"),
        (AudioChannelLayout::Surround71, "7.1"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.wav");
        let render = AudioRenderContract {
            channel_layout: layout,
            ..reference_plugin_export_contract()
        };
        let rate = render.sample_rate;
        let channels = layout.channel_count();
        let frames = rate as usize;
        write_surround_source(&source, frames, channels, speakers, rate, source_sample);
        for stems in [false, true] {
            let output = directory.path().join(if stems {
                "output.wavstems"
            } else {
                "output.mov"
            });
            let instance = catalog
                .create_instance(
                    "AE4C8B1910234F819CA26D315F8702A1",
                    render,
                    Some(state.clone()),
                )
                .unwrap();
            let pcm = render_surround_pcm(
                resolver.clone(),
                &source,
                &output,
                render,
                speakers,
                stems,
                instance,
                None,
            );
            for (index, bytes) in pcm.chunks_exact(size_of::<f32>()).enumerate() {
                let (frame, channel) = (index / channels, index % channels);
                let expected = source_sample(frame, channel) * gain * (channel + 1) as f32;
                assert_eq!(
                    f32::from_le_bytes(bytes.try_into().unwrap()),
                    expected,
                    "{output:?} frame {frame} channel {channel}"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires current Product, owned CLAP Surround fixture and FFmpeg PCM24"]
fn production_queue_clap_surround_preserves_speakers_in_mov_and_wav() {
    let material = |name| PathBuf::from(std::env::var_os(name).expect("native test material"));
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(
            material("MONDRIAN_CLAP_TEST_HELPER"),
            [material("MONDRIAN_CLAP_SURROUND_TEST_PLUGIN")],
        )
        .unwrap(),
    );
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog.clone()));
    // Gains follow FFmpeg's file order for each speaker set. The fixture applies
    // gains using CLAP speaker IDs, in a different plane order in each direction.
    let cases: [(AudioChannelLayout, &str, &str, &[u8]); 3] = [
        (
            AudioChannelLayout::Surround51Side,
            "5.1(side)",
            "side",
            &[1, 2, 3, 4, 10, 11],
        ),
        (
            AudioChannelLayout::Surround51Back,
            "5.1",
            "back",
            &[1, 2, 3, 4, 5, 6],
        ),
        (
            AudioChannelLayout::Surround71,
            "7.1",
            "wide",
            &[1, 2, 3, 4, 5, 6, 10, 11],
        ),
    ];
    for (layout, speakers, fixture_id, gains) in cases {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.wav");
        let render = AudioRenderContract {
            channel_layout: layout,
            ..reference_plugin_export_contract()
        };
        let rate = render.sample_rate;
        let channels = layout.channel_count();
        assert_eq!(gains.len(), channels);
        write_surround_source(
            &source,
            rate as usize,
            channels,
            speakers,
            rate,
            source_sample,
        );
        for (name, stems) in [("output.mov", false), ("output.wavstems", true)] {
            // The side descriptor also exposes a Main pair with exact push
            // configuration. It cold-starts in 5.1(side) for every request.
            let ids = [
                Some("side"),
                (fixture_id != "side").then_some(fixture_id),
                (layout == AudioChannelLayout::Surround71).then_some("aux"),
            ];
            for id in ids.into_iter().flatten() {
                let output = directory.path().join(format!("{id}-{name}"));
                let instance = catalog
                    .create_instance(&format!("org.mondrian.fixture.surround-{id}"), render, None)
                    .unwrap();
                let pcm = render_surround_pcm(
                    resolver.clone(),
                    &source,
                    &output,
                    render,
                    speakers,
                    stems,
                    instance,
                    (id == "aux").then_some(("clap.audio-input.0", "clap.audio-output.2")),
                );
                for (index, bytes) in pcm.chunks_exact(size_of::<f32>()).enumerate() {
                    let (frame, channel) = (index / channels, index % channels);
                    let expected = source_sample(frame, channel) * f32::from(gains[channel]) / 16.0;
                    assert_eq!(
                        f32::from_le_bytes(bytes.try_into().unwrap()),
                        expected,
                        "{id} {speakers} {name} frame {frame} channel {channel}",
                    );
                }
            }
        }
    }
}

#[test]
#[ignore = "requires current Product, owned CLAP Surround fixture and FFmpeg PCM24"]
fn production_queue_stereo_round_trip_through_native_71_sidechain() {
    production_queue_stereo_aux_round_trip(None, 1.0);
}

#[test]
#[ignore = "requires current Product, owned CLAP Surround fixture and FFmpeg PCM24"]
fn production_queue_clap_explicit_preset_routes_51_auxiliary_pcm() {
    production_queue_stereo_aux_round_trip(Some("Stereo with 5.1 Aux"), 0.5);
}

fn production_queue_stereo_aux_round_trip(preset_name: Option<&str>, expected_gain: f32) {
    use mondrian_audio::InstalledClapAudioProcessorSpecResolver;
    use mondrian_timeline::audio::{
        AudioProcessorOutputPort, AudioProcessorSidechainRoute, AudioRoute, AudioRouteDestination,
        AudioRouteSource,
    };

    let material = |name| PathBuf::from(std::env::var_os(name).expect("native test material"));
    let catalog = Arc::new(
        InstalledClapAudioProcessorSpecResolver::new(material("MONDRIAN_CLAP_TEST_HELPER"))
            .unwrap(),
    );
    catalog.install_library(material("MONDRIAN_CLAP_SURROUND_TEST_PLUGIN")).unwrap();
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog.clone()));
    let render = AudioRenderContract {
        channel_layout: AudioChannelLayout::Stereo,
        ..reference_plugin_export_contract()
    };
    let plugin_id = "org.mondrian.fixture.stereo-surround-relay";
    let selection = preset_name.map(|name| {
        let offers = catalog
            .audio_port_presets(
                plugin_id,
                render.channel_layout,
                &mondrian_core::ExecutionCancellationToken::new(),
            )
            .unwrap();
        assert_eq!(offers.len(), 2);
        offers
            .into_iter()
            .find(|offer| offer.name.as_deref() == Some(name))
            .unwrap()
            .selection
    });
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.wav");
    write_surround_source(
        &source,
        render.sample_rate as usize,
        2,
        "stereo",
        render.sample_rate,
        source_sample,
    );
    for (file, stems) in [("relay.mov", false), ("relay.wavstems", true)] {
        let pcm = render_pcm(
            resolver.clone(),
            &source,
            &directory.path().join(file),
            render,
            "stereo",
            stems,
            |sequence, source_track| {
                let target_track = sequence.add_audio_track();
                let plugins = [source_track, target_track].map(|track| {
                    let instance = catalog
                        .create_instance_with_port_configuration(plugin_id, render, None, selection)
                        .unwrap();
                    let id = instance.id;
                    sequence
                        .audio_program
                        .track_channels
                        .get_mut(&track)
                        .unwrap()
                        .strip
                        .pre_fader
                        .processors
                        .push(instance);
                    id
                });
                let [producer, receiver] = plugins;
                let program = &mut sequence.audio_program;
                program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
                    AudioRouteSource::ProcessorOutput {
                        processor_id: producer,
                        port: AudioProcessorOutputPort::Auxiliary {
                            bus_key: "clap.audio-output.2".into(),
                        },
                    },
                    receiver,
                    "clap.audio-input.1",
                ));
                program.routes.clear();
                program.routes.push(AudioRoute::new(
                    AudioRouteSource::ProcessorOutput {
                        processor_id: receiver,
                        port: AudioProcessorOutputPort::Main,
                    },
                    AudioRouteDestination::Output(program.outputs[0].id),
                ));
            },
        );
        for (index, sample) in pcm.chunks_exact(size_of::<f32>()).enumerate() {
            let frame = index / 2;
            let channel = index % 2;
            assert_eq!(
                f32::from_le_bytes(sample.try_into().unwrap()),
                source_sample(frame, channel) * expected_gain,
                "{file} {frame}:{channel}",
            );
        }
    }
}

#[test]
#[ignore = "requires the published ADB Room Mics Surround CLAP 4.16, normal Product, and FFmpeg PCM24"]
fn production_queue_published_adb_room_mics_preserves_dry_surround_speakers() {
    published_adb_room_mics_dry_surround(false, None);
}

#[test]
#[ignore = "requires the preset-capable published ADB Room Mics Surround CLAP 4.16, normal Product, and FFmpeg PCM24"]
fn production_queue_published_adb_room_mics_explicit_presets_preserve_dry_surround_speakers() {
    published_adb_room_mics_dry_surround(true, None);
}

#[test]
#[ignore = "requires the preset-capable published ADB Room Mics Surround CLAP 4.16, native worker, and FFmpeg PCM24"]
fn production_queue_published_adb_room_mics_stereo_in_51_out_preserves_front_pair() {
    published_adb_room_mics_dry_surround(true, Some(AudioChannelLayout::Surround51Side));
}

#[test]
#[ignore = "requires the preset-capable published ADB Room Mics Surround CLAP 4.16, native worker, and FFmpeg PCM24"]
fn production_queue_published_adb_room_mics_stereo_in_71_out_downmixes_each_speaker() {
    published_adb_room_mics_dry_surround(true, Some(AudioChannelLayout::Surround71));
}

fn published_adb_room_mics_dry_surround(explicit: bool, stereo_input: Option<AudioChannelLayout>) {
    use mondrian_audio::{probe_clap_plugin_registration, InstalledClapAudioProcessorSpecResolver};
    use mondrian_core::ExactAutomationCurve;
    use mondrian_timeline::audio::AudioProcessorDefinitionRef;

    let material = |name| PathBuf::from(std::env::var_os(name).expect("native test material"));
    let helper = material("MONDRIAN_CLAP_TEST_HELPER");
    let plugin = material("MONDRIAN_ADB_ROOM_MICS_CLAP");
    let catalog = Arc::new(InstalledClapAudioProcessorSpecResolver::new(helper.clone()).unwrap());
    catalog.install_library(plugin.clone()).unwrap();
    let plugin_id = "com.adbrecords.roommics.surround";
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog.clone()));
    if explicit {
        let stereo = catalog
            .audio_port_presets(
                plugin_id,
                AudioChannelLayout::Stereo,
                &mondrian_core::ExecutionCancellationToken::new(),
            )
            .unwrap();
        assert!(stereo.len() >= 2);
        assert_ne!(stereo[0].selection, stereo[1].selection);
    }
    let cases: &[_] = match stereo_input {
        Some(AudioChannelLayout::Surround51Side) => &[(
            AudioChannelLayout::Surround51Side,
            "5.1(side)",
            "Stereo in, 5.1 Surround out",
        )],
        Some(AudioChannelLayout::Surround71) => &[(
            AudioChannelLayout::Surround71,
            "7.1",
            "Stereo in, 7.1 Surround out",
        )],
        Some(layout) => panic!("no ADB test preset for {layout}"),
        None => &[
            (
                AudioChannelLayout::Surround51Side,
                "5.1(side)",
                "5.1 Surround",
            ),
            (AudioChannelLayout::Surround71, "7.1", "7.1 Surround"),
        ],
    };
    for &(layout, speakers, preset_name) in cases {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("impulses.wav");
        let render = AudioRenderContract {
            channel_layout: layout,
            ..reference_plugin_export_contract()
        };
        let rate = render.sample_rate;
        let frames = rate as usize;
        let channels = layout.channel_count();
        // The published plug-in ramps its dry gain at activation.
        let impulse_start = frames / 4;
        let impulse = |frame, channel| {
            if (stereo_input != Some(AudioChannelLayout::Surround51Side)
                || channel < AudioChannelLayout::Stereo.channel_count())
                && frame == impulse_start + 1024 * (channel + 1)
            {
                0.125
            } else {
                0.0
            }
        };
        write_surround_source(&source, frames, channels, speakers, rate, impulse);
        let registration =
            probe_clap_plugin_registration(&helper, &plugin, plugin_id, render, None).unwrap();
        let mix = registration.parameters.iter().find(|p| p.name == "Mix").unwrap();
        let mix_id = mix.parameter_id().unwrap();
        let selection = explicit.then(|| {
            let preset = catalog
                .audio_port_presets(
                    plugin_id,
                    layout,
                    &mondrian_core::ExecutionCancellationToken::new(),
                )
                .unwrap()
                .into_iter()
                .find(|preset| preset.name.as_deref() == Some(preset_name))
                .expect("the published plugin offers the named preset");
            if stereo_input.is_some() {
                assert_eq!(
                    preset.main_input,
                    mondrian_audio::ClapMainAudioInput::Converted(AudioChannelLayout::Stereo)
                );
            }
            preset.selection
        });
        let mut instance = catalog
            .create_instance_with_port_configuration(plugin_id, render, None, selection)
            .unwrap();
        if let Some(selection) = selection {
            assert!(matches!(
                &instance.definition,
                AudioProcessorDefinitionRef::Clap {
                    audio_port_config: Some(id), binary_sha256: Some(hash), ..
                } if *id == selection.id && *hash == selection.binary_sha256
            ));
        }
        instance
            .parameters
            .get_mut(&mix_id)
            .unwrap()
            .set_automation(ExactAutomationCurve::new(mix_id, mix.min_value).unwrap())
            .unwrap();
        let dry = render_surround_pcm(
            resolver.clone(),
            &source,
            &directory.path().join("dry.wavstems"),
            render,
            speakers,
            true,
            instance,
            None,
        );
        for (index, sample) in dry.chunks_exact(size_of::<f32>()).enumerate() {
            let (frame, channel) = (index / channels, index % channels);
            let actual = f32::from_le_bytes(sample.try_into().unwrap());
            let expected = if stereo_input == Some(AudioChannelLayout::Surround71) {
                use mondrian_core::AudioChannelPosition::*;
                let fold = |speaker| {
                    let source_channel = (0..channels)
                        .find(|&lane| layout.channel_position(lane) == Some(speaker))
                        .unwrap();
                    impulse(frame, source_channel)
                };
                let surround = match layout.channel_position(channel) {
                    Some(FrontLeft) => fold(FrontCenter) + fold(BackLeft) + fold(SideLeft),
                    Some(FrontRight) => fold(FrontCenter) + fold(BackRight) + fold(SideRight),
                    _ => 0.0,
                };
                if channel < AudioChannelLayout::Stereo.channel_count() {
                    impulse(frame, channel) + surround * std::f32::consts::FRAC_1_SQRT_2
                } else {
                    0.0
                }
            } else {
                impulse(frame, channel)
            };
            let error = (actual - expected).abs();
            // Quantize the fractional Lo/Ro coefficients to signed PCM24.
            // All zero and unity-gain impulses remain exact.
            let tolerance = if expected == 0.0 || expected == 0.125 {
                0.0
            } else {
                2.0_f32.powi(-23)
            };
            assert!(
                error <= tolerance,
                "{speakers} dry {frame}:{channel}: {actual} != {expected}"
            );
        }
    }
}

#[test]
#[ignore = "requires the published IEM MultiEQ VST3, normal Product, and FFmpeg PCM24"]
fn production_queue_published_multieq_filters_each_surround_speaker() {
    use mondrian_audio::probe_vst3_plugin_registration;
    use mondrian_core::ExactAutomationCurve;

    let material = |name| PathBuf::from(std::env::var_os(name).expect("native test material"));
    let helper = material("MONDRIAN_VST3_TEST_HELPER");
    let plugin = material("MONDRIAN_IEM_MULTIEQ_VST3");
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(helper.clone(), [plugin.clone()])
            .unwrap(),
    );
    let listed = catalog.descriptors();
    let descriptor = listed.iter().find(|descriptor| descriptor.name == "MultiEQ").unwrap();
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog.clone()));
    let impulse_frame = |channel| 4096 * (channel + 1);
    let impulse = |frame, channel| {
        if frame == impulse_frame(channel) {
            0.25_f32
        } else {
            0.0
        }
    };
    for (layout, speakers) in [
        (AudioChannelLayout::Front30, "3.0"),
        (AudioChannelLayout::Front31, "3.1"),
        (AudioChannelLayout::Surround51Side, "5.1(side)"),
        (AudioChannelLayout::Surround71, "7.1"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.wav");
        let render = AudioRenderContract {
            channel_layout: layout,
            ..reference_plugin_export_contract()
        };
        let channels = layout.channel_count();
        let frames = render.sample_rate as usize;
        write_surround_source(
            &source,
            frames,
            channels,
            speakers,
            render.sample_rate,
            impulse,
        );
        let registration =
            probe_vst3_plugin_registration(&helper, &plugin, &descriptor.class_id, render, None)
                .unwrap();
        let original = catalog.create_instance(&descriptor.class_id, render, None).unwrap();
        let render_case = |wet: bool| {
            let mut instance = original.clone();
            let mut set = |name: &str, value: f64| {
                let parameter = registration
                    .parameters
                    .iter()
                    .find(|parameter| parameter.name.trim() == name)
                    .unwrap_or_else(|| panic!("MultiEQ parameter {name}"));
                let id = parameter.parameter_id().unwrap();
                instance
                    .parameters
                    .get_mut(&id)
                    .unwrap()
                    .set_automation(ExactAutomationCurve::new(id, value).unwrap())
                    .unwrap();
            };
            set("Bypass", 0.0);
            set("Number of input channels", 0.0);
            for band in 1..=6 {
                set(
                    &format!("Filter Enablement {band}"),
                    f64::from(wet && band == 2),
                );
            }
            set("Filter Type 2", 0.5);
            set("Filter Frequency 2", 0.375);
            set("Filter Q 2", 0.2);
            set("Filter Gain 2", 0.95);
            let stem = directory.path().join(if wet { "wet.wavstems" } else { "dry.wavstems" });
            render_surround_pcm(
                resolver.clone(),
                &source,
                &stem,
                render,
                speakers,
                true,
                instance,
                None,
            )
            .chunks_exact(size_of::<f32>())
            .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()))
            .collect::<Vec<_>>()
        };
        let dry = render_case(false);
        let wet = render_case(true);
        let sample = |frame, channel| wet[frame * channels + channel];
        let epsilon = 2.0_f32 / (1 << 23) as f32;
        assert!(
            (1..128).any(|offset| sample(impulse_frame(0) + offset, 0).abs() > 1e-3),
            "enabled EQ must produce an observable filter response",
        );
        for frame in 0..frames {
            for channel in 0..channels {
                assert_eq!(dry[frame * channels + channel], impulse(frame, channel));
                let reference_frame = frame
                    .checked_sub(impulse_frame(channel))
                    .map(|offset| impulse_frame(0) + offset);
                let expected = reference_frame.map_or(0.0, |reference| sample(reference, 0));
                let actual = sample(frame, channel);
                assert!(
                    (actual - expected).abs() <= epsilon,
                    "{speakers}, frame {frame}, speaker {channel}: {actual} != {expected}",
                );
            }
        }
    }
}

fn render_surround_pcm(
    resolver: Arc<IsolatedAudioProcessorResolver>,
    source: &Path,
    output: &Path,
    render: AudioRenderContract,
    speakers: &str,
    stems: bool,
    instance: mondrian_timeline::AudioProcessorInstance,
    auxiliary: Option<(&str, &str)>,
) -> Vec<u8> {
    use mondrian_timeline::audio::{
        AudioChannelStripOutputPort, AudioProcessorOutputPort, AudioProcessorSidechainRoute,
        AudioRoute, AudioRouteDestination, AudioRouteSource,
    };

    render_pcm(
        resolver,
        source,
        output,
        render,
        speakers,
        stems,
        |sequence, source_track| {
            let output_id = sequence.audio_program.outputs[0].id;
            if let Some((input_key, output_key)) = auxiliary {
                let effect_track = sequence.add_audio_track();
                let instance_id = instance.id;
                let program = &mut sequence.audio_program;
                program
                    .track_channels
                    .get_mut(&effect_track)
                    .unwrap()
                    .strip
                    .pre_fader
                    .processors
                    .push(instance);
                program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
                    AudioRouteSource::Track {
                        track_id: source_track,
                        port: AudioChannelStripOutputPort::PostMute,
                    },
                    instance_id,
                    input_key,
                ));
                program.routes.clear();
                program.routes.push(AudioRoute::new(
                    AudioRouteSource::ProcessorOutput {
                        processor_id: instance_id,
                        port: AudioProcessorOutputPort::Auxiliary { bus_key: output_key.into() },
                    },
                    AudioRouteDestination::Output(output_id),
                ));
            } else {
                sequence.audio_program.outputs[0].strip.pre_fader.processors.push(instance);
            }
        },
    )
}

fn render_pcm(
    resolver: Arc<IsolatedAudioProcessorResolver>,
    source: &Path,
    output: &Path,
    render: AudioRenderContract,
    speakers: &str,
    stems: bool,
    configure: impl FnOnce(&mut mondrian_timeline::Sequence, mondrian_core::TrackId),
) -> Vec<u8> {
    let rate = render.sample_rate;
    let layout = render.channel_layout;
    let channels = layout.channel_count();
    let frames = rate as usize;
    let queue = RenderQueue::new_with_audio_processor_resolver(resolver);
    let mut config = dummy_config(&output.to_string_lossy());
    config.timeline.range =
        TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 24 };
    let sequence = &mut config.timeline.sequence;
    sequence.settings.frame_rate = Rational::FPS_24;
    sequence.settings.audio_sample_rate = rate;
    sequence.settings.audio_channel_layout = layout;
    let asset = AssetId::new();
    let component = AudioSourceComponentId::primary();
    let source_track = sequence.audio_tracks[0].id;
    sequence
        .add_media_audio_clip(
            source_track,
            Clip::new(asset, TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
            component,
        )
        .unwrap();
    let output_id = sequence.audio_program.outputs[0].id;
    configure(sequence, source_track);
    let mut dependency = test_media_dependency(
        source.to_path_buf(),
        None,
        AssetMediaInterpretation::default(),
        None,
    );
    dependency.audio_components.insert(
        component,
        mondrian_media::AudioSourceSelection::new(
            0,
            mondrian_media::info::ChannelLayout::Exact(layout),
            MediaFileFingerprint::capture(source),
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
    let id = queue.enqueue(RenderJob::new(config)).unwrap();
    assert!(wait_until(30_000, || queue
        .list_jobs()
        .iter()
        .any(|job| job.id == id && job.status.is_terminal())));
    let job = queue.list_jobs().into_iter().find(|job| job.id == id).unwrap();
    let closed = queue.shutdown_and_wait(Duration::from_secs(2));
    assert!(closed.all_resources_released(), "{closed:?}");
    assert!(
        matches!(job.status, JobStatus::Completed),
        "{layout:?} {stems}: {job:?}"
    );
    assert!(
        closed.audio_native_children.children_registered >= 1,
        "{closed:?}"
    );

    let artifact = if stems {
        output.join(crate::audio_stems::stem_file_name(0, output_id))
    } else {
        output.to_path_buf()
    };
    let audio = crate::validator::probe_export_output(&artifact).unwrap().audio.unwrap();
    assert_eq!(
        audio.channel_layout.as_deref(),
        Some(speakers),
        "{artifact:?}"
    );
    assert_eq!(audio.channels, Some(channels as u32));
    assert_eq!(audio.sample_rate, Some(rate));
    let pcm = decode_output_pcm(&artifact);
    assert_eq!(pcm.len(), frames * channels * size_of::<f32>());
    pcm
}

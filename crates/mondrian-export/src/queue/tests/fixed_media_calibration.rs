use super::*;

#[test]
fn fixed_media_calibration_uses_the_same_native_decode_across_output_times() {
    verify_fixed_media_calibration(false, None, false);
}

#[test]
#[ignore = "real GPU Export calibration qualification; run independently"]
fn fixed_media_calibration_matches_production_gpu_export() {
    verify_fixed_media_calibration(true, None, false);
}

#[test]
#[ignore = "real GPU Export grain output matte qualification"]
fn fixed_media_calibration_mixes_original_through_screen_mattes_on_gpu() {
    verify_fixed_media_calibration(
        true,
        Some(GrainTestProtection {
            combination: mondrian_effects::MaskCombineMode::Screen,
            layer_matte: None,
            color_match: None,
            feather_radius: 0.0,
            view_matte: false,
        }),
        false,
    );
}

#[test]
#[ignore = "real GPU Export grain output matte qualification"]
fn fixed_media_calibration_mixes_original_through_multiply_mattes_on_gpu() {
    verify_fixed_media_calibration(
        true,
        Some(GrainTestProtection {
            combination: mondrian_effects::MaskCombineMode::Multiply,
            layer_matte: None,
            color_match: None,
            feather_radius: 0.0,
            view_matte: false,
        }),
        false,
    );
}

#[test]
#[ignore = "real GPU Export centered external alpha matte qualification"]
fn fixed_media_calibration_mixes_a_centered_external_alpha_matte() {
    verify_fixed_media_calibration(
        true,
        Some(GrainTestProtection {
            combination: mondrian_effects::MaskCombineMode::Screen,
            layer_matte: Some(GrainTestLayerMatte {
                channel: mondrian_effects::SetMatteChannel::Alpha,
                invert: false,
                stretch: false,
            }),
            color_match: None,
            feather_radius: 0.0,
            view_matte: false,
        }),
        false,
    );
}

#[test]
#[ignore = "real GPU Export stretched external luminance matte qualification"]
fn fixed_media_calibration_mixes_a_stretched_inverted_external_luminance_matte() {
    verify_fixed_media_calibration(
        true,
        Some(GrainTestProtection {
            combination: mondrian_effects::MaskCombineMode::Multiply,
            layer_matte: Some(GrainTestLayerMatte {
                channel: mondrian_effects::SetMatteChannel::Luminance,
                invert: true,
                stretch: true,
            }),
            color_match: None,
            feather_radius: 0.0,
            view_matte: false,
        }),
        false,
    );
}

#[test]
#[ignore = "real GPU Export post-combination feather qualification"]
fn fixed_media_calibration_renders_authored_denoise_with_rgb_and_layer_mattes() {
    verify_fixed_media_calibration(true, Some(authored_denoise_protection()), true);
}

#[test]
#[ignore = "real GPU Export of the source-pixel Denoise preview window"]
fn fixed_media_calibration_renders_authored_denoise_preview_window() {
    verify_grain_export(
        true,
        Some(authored_denoise_protection()),
        true,
        GrainTestView::Preview,
    );
}

#[test]
#[ignore = "real GPU Export of the fixed-source Denoise sample display"]
fn fixed_media_calibration_renders_the_fixed_sample_picture() {
    verify_grain_export(
        true,
        Some(authored_denoise_protection()),
        true,
        GrainTestView::Samples,
    );
}

fn authored_denoise_protection() -> GrainTestProtection {
    GrainTestProtection {
        combination: mondrian_effects::MaskCombineMode::Screen,
        layer_matte: Some(GrainTestLayerMatte {
            channel: mondrian_effects::SetMatteChannel::Alpha,
            invert: false,
            stretch: false,
        }),
        color_match: Some(mondrian_effects::GrainColorMatchMode::Rgb),
        feather_radius: 3.0,
        view_matte: false,
    }
}

#[test]
#[ignore = "real GPU Export observation of the feathered matte"]
fn fixed_media_calibration_observes_the_feathered_temporal_matte() {
    verify_fixed_media_calibration(
        true,
        Some(GrainTestProtection {
            combination: mondrian_effects::MaskCombineMode::Multiply,
            layer_matte: Some(GrainTestLayerMatte {
                channel: mondrian_effects::SetMatteChannel::Luminance,
                invert: true,
                stretch: true,
            }),
            color_match: Some(mondrian_effects::GrainColorMatchMode::Luminance),
            feather_radius: 100.0,
            view_matte: true,
        }),
        false,
    );
}

#[derive(Clone, Copy, Debug)]
struct GrainTestLayerMatte {
    channel: mondrian_effects::SetMatteChannel,
    invert: bool,
    stretch: bool,
}

#[derive(Clone, Copy, Debug)]
struct GrainTestProtection {
    combination: mondrian_effects::MaskCombineMode,
    layer_matte: Option<GrainTestLayerMatte>,
    color_match: Option<mondrian_effects::GrainColorMatchMode>,
    feather_radius: f32,
    view_matte: bool,
}

fn verify_fixed_media_calibration(
    verify_gpu: bool,
    protection: Option<GrainTestProtection>,
    authored_denoise: bool,
) {
    verify_grain_export(
        verify_gpu,
        protection,
        authored_denoise,
        GrainTestView::Final,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GrainTestView {
    Final,
    Preview,
    Samples,
    MatchedGrain,
}

#[test]
fn fixed_media_calibration_matches_film_grain_on_forward_and_reversed_clips() {
    verify_grain_export(false, None, false, GrainTestView::MatchedGrain);
}

fn verify_grain_export(
    verify_gpu: bool,
    protection: Option<GrainTestProtection>,
    authored_denoise: bool,
    view: GrainTestView,
) {
    let preview_window = view == GrainTestView::Preview;
    let samples = view == GrainTestView::Samples;
    let matched = view == GrainTestView::MatchedGrain;
    use mondrian_core::VisualSourceReference;
    use mondrian_effects::{
        grain_calibration::{calibrate_grain, GrainCalibrationRequest, GrainCalibrationSettings},
        grain_spatial::{GrainSpatialGrade, GrainSpatialShaping},
        grain_temporal::GrainTemporalGrade,
        instantiate_effect_node, register_effect_definition, EffectColorDomain,
        EffectColorDomainContract, EffectDefinition, EffectExecutionContract, EffectExecutionModes,
        EffectRenderOp, EffectRoiPropagation, EffectType, EffectValueFormat,
        EffectWorkingPrecision, PreparedQualifier, QualifierAuthoring, QualifierMode,
    };
    use mondrian_renderer::timeline_auxiliary_frame_view;
    use mondrian_timeline::PictureSourceExtent;

    const FIXTURE: &[u8] = include_bytes!("../../../../../tests/fixtures/small/h264-bframes.mp4");
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("calibration.mp4");
    std::fs::write(&path, FIXTURE).unwrap();
    let probe = mondrian_media::probe_media_info(&path).unwrap();
    let stream = probe.primary_video().unwrap();
    assert!(stream.frame_rate_proven);
    let duration = stream.duration.unwrap();
    let end =
        TimelineTime::new(i64::try_from(duration.as_nanos()).unwrap(), 1_000_000_000).unwrap();
    let available = PictureSourceExtent::TimelineRange(
        mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, end).unwrap(),
    );
    let resolution = Resolution { width: stream.width, height: stream.height };
    let mut dependency = test_media_dependency(
        path,
        Some(ColorSpace::Rec709),
        AssetMediaInterpretation::default(),
        None,
    );
    dependency.source_video_stream = Some(stream.clone());
    dependency.video_stream_index = Some(stream.index);
    dependency.source_resolution = Some(resolution);
    dependency.picture = Some(stream.picture);
    dependency.picture_source_extent = Some(available);

    let sequence = Sequence::new("fixed source calibration");
    let context = sequence
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .unwrap();
    let asset_id = AssetId::new();
    let mut media = TimelineMediaPlan {
        analysis: None,
        placement: TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: mondrian_core::SequenceRevision::INITIAL,
            clip_id: mondrian_core::ClipId::new(),
            clip_time: TimelineTime::ZERO,
            endpoint: mondrian_core::timeline_data::TimelineClipEndpointContext::Ordinary,
        },
        asset_id,
        color_space_override: None,
        pixel_aspect_ratio_override: None,
        field_order_override: None,
        alpha_interpretation: AlphaInterpretation::Straight,
        frame_rate_override: None,
        source_sample: mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        transform: [1., 0., 0., 0., 1., 0.],
        effect_graph: identity_compiled_effect_graph().unwrap(),
        frame_seed: 0,
        auto_tone_map: false,
    };
    let fixed = media.fixed_source_frame(4, stream, available).unwrap().unwrap();
    assert_eq!(fixed.time(), TimelineTime::new(4, 25).unwrap());
    assert_eq!(
        media.fixed_source_frame(30, stream, available).unwrap(),
        None
    );
    assert_eq!(
        media.fixed_source_frame(1, stream, PictureSourceExtent::Still).unwrap(),
        None
    );
    let mut unproven = stream.clone();
    unproven.frame_rate_proven = false;
    assert_eq!(
        media.fixed_source_frame(4, &unproven, available).unwrap(),
        None
    );
    media.frame_rate_override = Some(Rational::new(30_000, 1_001));
    assert_eq!(
        media.fixed_source_frame(4, &unproven, available).unwrap().unwrap().time(),
        TimelineTime::new(1001, 7500).unwrap()
    );
    media.frame_rate_override = None;

    let mut dependencies = HashMap::from([(asset_id, dependency)]);
    let mut session = ExportVisualRenderSession::default();
    let mut cache = HashMap::new();
    let cancellation = ExecutionCancellationToken::new();
    let settings = GrainCalibrationSettings::new(16, 8).unwrap();
    let fixed_request = GrainCalibrationRequest::new(4, settings).unwrap();
    let resolve = |session: &mut ExportVisualRenderSession,
                   dependencies: &HashMap<_, _>,
                   media: &TimelineMediaPlan,
                   request| {
        let mut source = grain_calibration::CalibrationSourceContext {
            media_dependencies: dependencies,
            color_context: &context,
            decode_context: &mut session.decode_context,
            cancellation: &cancellation,
        };
        session
            .grain_calibration
            .resolve(
                media,
                request,
                &mut source,
                session.composite_scratch.color_execution_mut(),
            )
            .map(|observation| {
                observation.and_then(|observation| {
                    assert_eq!(observation.picture.target, fixed);
                    assert_eq!(observation.picture.extent, EffectFrameExtent::new(64, 64));
                    assert_eq!(
                        observation.picture.sampling,
                        mondrian_core::ImageSampling::UNIT_SQUARE
                    );
                    assert_eq!(
                        observation.picture.fingerprint,
                        dependencies[&asset_id].source_fingerprint
                    );
                    assert_eq!(observation.picture.video_stream_index, stream.index);
                    observation.profile
                })
            })
    };
    let mut first_decode = None;
    let mut first_profile = None;
    let mut cached_profile = None;
    for current in [0, 12, 3, 9] {
        media.placement.clip_time = TimelineTime::new(current, 25).unwrap();
        media.frame_seed = current;
        media.source_sample = if current == 3 {
            mondrian_core::SourceSampleTarget::strict_predecessor(media.placement.clip_time)
        } else {
            mondrian_core::SourceSampleTarget::covering(media.placement.clip_time)
        };
        let mut sample = media.clone();
        sample.source_sample = media.fixed_source_frame(4, stream, available).unwrap().unwrap();
        assert_eq!(sample.source_sample, fixed);
        let (key, request) = prepare_export_media_decode(
            &dependencies,
            &sample,
            Some(resolution),
            &context,
            None,
            ExportDecodedSourceRoute::CpuWorking,
        )
        .unwrap();
        let decoded = decode_export_picture(
            key,
            request,
            &mut cache,
            None,
            &mut session,
            &cancellation,
            ExportDecodedSourceRoute::CpuWorking,
            Some(resolution),
            sample.effect_graph.requires_processor_input_service(),
        )
        .unwrap();
        if let Some(first) = &first_decode {
            assert!(Arc::ptr_eq(first, &decoded));
        } else {
            first_decode = Some(decoded.clone());
        }
        let frame = decoded.cpu_frame().unwrap();
        assert_eq!(
            (frame.descriptor().width, frame.descriptor().height),
            (64, 64)
        );
        assert_eq!(
            frame.rgba_f32().sampling,
            mondrian_core::ImageSampling::UNIT_SQUARE
        );
        let diagnostics = decoded.decode_diagnostics.as_ref().unwrap();
        assert!(diagnostics.selected_pts.is_some_and(|pts| pts > 0));
        assert_eq!(diagnostics.selected_pts, diagnostics.requested_pts);
        let profile = calibrate_grain(
            timeline_auxiliary_frame_view(frame),
            settings,
            &cancellation,
        )
        .unwrap()
        .unwrap();
        let cached = resolve(&mut session, &dependencies, &media, fixed_request).unwrap().unwrap();
        assert_eq!(cached.as_ref(), &profile);
        if let Some(first) = &cached_profile {
            assert!(Arc::ptr_eq(first, &cached));
        } else {
            cached_profile = Some(cached);
        }
        if let Some(first) = &first_profile {
            assert_eq!(first, &profile);
        } else {
            eprintln!("Fixed source sample {:?}, PTS {:?}, actual grid 64×64, calibration sigma {:?}, usable blocks {}", fixed.time(), diagnostics.selected_pts, profile.sigma, profile.valid_blocks);
            first_profile = Some(profile);
        }
    }
    assert_eq!(cache.len(), 1);
    let adjusted_request =
        GrainCalibrationRequest::new(4, GrainCalibrationSettings::new(24, 6).unwrap()).unwrap();
    let adjusted = resolve(&mut session, &dependencies, &media, adjusted_request).unwrap().unwrap();
    assert!(!Arc::ptr_eq(cached_profile.as_ref().unwrap(), &adjusted));
    assert_ne!(cached_profile.as_ref().unwrap().windows, adjusted.windows);

    let automatic = cached_profile.as_ref().unwrap();
    let manual_request = |window: mondrian_effects::grain_calibration::GrainCalibrationWindow| {
        let [x, y] = window.origin;
        let [width, height] = window.size;
        let center = [x + width / 2, y + height / 2];
        let settings = GrainCalibrationSettings::manual(16, &[center]).unwrap();
        GrainCalibrationRequest::new(4, settings).unwrap()
    };
    let manual_a = manual_request(automatic.windows[0]);
    let manual_b = manual_request(automatic.windows[1]);
    let resolve_manual = |session: &mut ExportVisualRenderSession, request| {
        resolve(session, &dependencies, &media, request).unwrap().unwrap()
    };
    let first_window = resolve_manual(&mut session, manual_a);
    let moved_window = resolve_manual(&mut session, manual_b);
    let first_again = resolve_manual(&mut session, manual_a);
    assert_eq!(&*first_window.windows, &automatic.windows[..1]);
    assert_eq!(&*moved_window.windows, &automatic.windows[1..2]);
    assert!(!Arc::ptr_eq(&first_window, &moved_window));
    assert!(Arc::ptr_eq(&first_window, &first_again));

    session.release_decode_sessions().unwrap();
    let old = dependencies.get(&asset_id).unwrap();
    let old_path = old.path.clone();
    let replacement = root.path().join("replacement.mp4");
    std::fs::write(&replacement, FIXTURE).unwrap();
    // Observe a replacement through the same absolute locator and verify
    // that source revision alone invalidates the decoded calibration key.
    let old_revision = old.source_fingerprint;
    std::fs::remove_file(&old_path).unwrap();
    std::fs::rename(&replacement, &old_path).unwrap();
    let error = resolve(&mut session, &dependencies, &media, fixed_request).unwrap_err();
    assert!(error.contains("source revision changed"));
    let revision = MediaFileFingerprint::capture(&old_path);
    assert_ne!(revision, old_revision);
    dependencies.get_mut(&asset_id).unwrap().source_fingerprint = revision;
    let replaced = resolve(&mut session, &dependencies, &media, fixed_request).unwrap().unwrap();
    assert!(!Arc::ptr_eq(cached_profile.as_ref().unwrap(), &replaced));
    assert_eq!(cached_profile.as_ref().unwrap().as_ref(), replaced.as_ref());
    media.source_sample = fixed;
    let (key, _) = prepare_export_media_decode(
        &dependencies,
        &media,
        Some(resolution),
        &context,
        None,
        ExportDecodedSourceRoute::CpuWorking,
    )
    .unwrap();
    assert!(!cache.contains_key(&key));

    let step = TimelineTime::new(1, 25).unwrap();
    let temporal = GrainTemporalGrade::awaiting_source_calibration(
        [Some(TimelineTime::new(-1, 25).unwrap()), Some(step)],
        fixed_request,
        1.0,
        0.9,
    )
    .unwrap();
    let spatial = GrainSpatialGrade::awaiting_source_calibration(
        fixed_request,
        [2.0; 3],
        GrainSpatialShaping::default(),
    )
    .unwrap();
    let qualifiers = protection.map(|protection| {
        let mut grades = [(0.02, 0.26, 0.8), (0.04, 0.35, 0.0)].map(|(low, high, blur)| {
            Arc::new(
                PreparedQualifier::new(
                    QualifierAuthoring {
                        mode: QualifierMode::Hsl,
                        hue_center_degrees: 0.0,
                        hue_width_degrees: 360.0,
                        hue_softness_degrees: 0.0,
                        saturation_low: 0.0,
                        saturation_high: 1.0,
                        saturation_softness: 0.0,
                        luminance_low: low,
                        luminance_high: high,
                        luminance_softness: 0.04,
                        samples: None,
                        three_d_tolerance: 0.0,
                        three_d_softness: 0.0,
                        denoise_radius: 0,
                        blur_radius: blur,
                        clean_black: 0.0,
                        clean_white: 0.0,
                    },
                    WorkingColorSpace::LinearRec709,
                )
                .unwrap(),
            )
        });
        if let Some(mode) = protection.color_match {
            grades[0] = Arc::new(
                PreparedQualifier::new_color_match(
                    mode,
                    [0.15, 0.22, 0.31],
                    0.09,
                    0.18,
                    false,
                    WorkingColorSpace::LinearRec709,
                )
                .unwrap()
                .unwrap(),
            );
        }
        (grades, protection)
    });
    let halo = spatial.halo().max(qualifiers.as_ref().map_or(0, |(grades, _)| {
        grades.iter().map(|grade| grade.input_halo()).max().unwrap_or(0)
    }));
    let kind = if matched {
        EffectType::Grain
    } else if authored_denoise {
        EffectType::Denoise
    } else {
        EffectType::External(format!(
            "test.export.source-calibrated-grain.{verify_gpu}.{protection:?}"
        ))
    };
    let parameter = mondrian_core::ParameterId::new("mondrian.test.res01.matte_source").unwrap();
    let mut definition = EffectDefinition::new(
        kind.key(),
        "Source calibrated grain",
        Default::default(),
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_execution_contract(EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        temporal_input: temporal.temporal_extent(),
        roi_propagation: if protection.is_some_and(|settings| settings.feather_radius > 0.0) {
            EffectRoiPropagation::FullFrame
        } else {
            EffectRoiPropagation::Expand { horizontal_pixels: halo, vertical_pixels: halo }
        },
        ..EffectExecutionContract::IDENTITY
    });
    let layer_reference = protection.and_then(|controls| controls.layer_matte).map(|_| {
        let matte_id = AssetId::new();
        let matte_path = root.path().join("denoise-matte.ppm");
        let mut bytes = b"P6\n3 2\n255\n".to_vec();
        bytes.extend([
            255, 0, 0, 0, 255, 0, 0, 0, 255, 24, 24, 24, 160, 32, 80, 240, 240, 240,
        ]);
        std::fs::write(&matte_path, bytes).unwrap();
        let mut dependency = test_media_dependency(matte_path, None, Default::default(), None);
        dependency.source_resolution = Some(Resolution { width: 3, height: 2 });
        dependencies.insert(matte_id, dependency);
        VisualSourceReference::Asset { asset_id: matte_id, retime: Default::default() }
    });
    if let Some(reference) = layer_reference {
        definition = definition.with_property(
            mondrian_core::PropertyDescriptor::new(
                "matte_source",
                "Layer matte",
                mondrian_core::PropertyValue::VisualSource(reference),
            )
            .with_parameter_id(parameter.clone()),
        );
    }
    if !authored_denoise && !matched {
        register_effect_definition(definition.with_branching_graph_builder(Arc::new(
            move |effect, _, graph| {
                let entering = graph.current_output();
                let current = graph.append_unary(EffectRenderOp::TemporalGrain { grade: temporal });
                let view_matte = protection.is_some_and(|controls| controls.view_matte);
                let (original, filtered) = if view_matte {
                    (current, None)
                } else {
                    (
                        entering,
                        Some(graph.append_unary(EffectRenderOp::SpatialGrain { grade: spatial })),
                    )
                };
                if let Some(([color, secondary], protection)) = &qualifiers {
                    let mut qualify = |qualifier: &Arc<PreparedQualifier>| {
                        graph.set_current_output(original);
                        graph.append_unary_in_domain(
                            EffectRenderOp::Qualifier { qualifier: Arc::clone(qualifier) },
                            EffectColorDomainContract {
                                input: EffectColorDomain::SceneLinearRgb,
                                output: EffectColorDomain::AlphaMask,
                            },
                        )
                    };
                    let left = qualify(color);
                    let right = if let Some(layer) = protection.layer_matte {
                        let source = graph.append_visual_source_input(
                            effect,
                            &parameter,
                            EffectValueFormat::new(
                                EffectWorkingPrecision::Float32,
                                EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            ),
                            EffectColorDomainContract::SCENE_LINEAR,
                        )?;
                        graph.add_layer_matte(
                            original,
                            source,
                            layer.channel,
                            layer.invert,
                            layer.stretch,
                        )
                    } else {
                        qualify(secondary)
                    };
                    let matte =
                        graph.add_mask_combine_with_mode(left, right, protection.combination);
                    graph.set_current_output(matte);
                    let matte = graph.append_matte_feather(protection.feather_radius)?;
                    if let Some(filtered) = filtered {
                        let mix = graph.add_matte_mix_with_amount(filtered, original, matte, 0.65);
                        graph.set_current_output(mix);
                    } else {
                        graph.append_unary_in_domain(
                            EffectRenderOp::MattePreview { invert: false },
                            EffectColorDomainContract {
                                input: EffectColorDomain::AlphaMask,
                                output: EffectColorDomain::SceneLinearRgb,
                            },
                        );
                    }
                }
                Ok(())
            },
        )))
        .unwrap();
    }
    let mut sequence = sequence;
    sequence.settings.frame_rate = Rational::new(25, 1);
    sequence.settings.resolution = resolution;
    let clip_duration = TimelineTime::new(12, 25).unwrap();
    let mut forward = Clip::new(asset_id, TimelineTime::ZERO, clip_duration).unwrap();
    let mut reverse = Clip::new(asset_id, clip_duration, clip_duration).unwrap();
    reverse
        .set_constant_source_time_map(end, mondrian_core::TimeScale::new(-1, 1).unwrap())
        .unwrap();
    for (clip, detail_radius, reverse) in [(&mut forward, 3.0, false), (&mut reverse, 0.05, true)] {
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        if matched {
            use mondrian_core::PropertyValue;
            for (key, value) in [
                ("sample_frame", PropertyValue::Int(4)),
                ("source_match", PropertyValue::Float(100.0)),
                ("blend_mode", PropertyValue::Enum("add".into())),
            ] {
                effect
                    .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                    .unwrap();
            }
        }
        if authored_denoise {
            use mondrian_core::{Color, PropertyValue};
            let options = protection.expect("authored fixture covers output protection");
            let window = automatic.windows[0];
            let center = [
                (window.origin[0] + window.size[0] / 2) as f32,
                (window.origin[1] + window.size[1] / 2) as f32,
            ];
            for (name, value) in [
                ("sample_frame", PropertyValue::Int(4)),
                ("sample_selection", PropertyValue::Enum("manual".into())),
                ("sample_count", PropertyValue::Int(1)),
                ("sample_size", PropertyValue::Int(16)),
                ("sample_1", PropertyValue::Vec2(center.into())),
                (
                    "temporal_enabled",
                    PropertyValue::Bool(!preview_window || !reverse),
                ),
                ("temporal_amount", PropertyValue::Float(90.0)),
                ("detail_amount", PropertyValue::Float(0.5)),
                ("detail_radius", PropertyValue::Float(detail_radius)),
                ("blend_amount", PropertyValue::Float(65.0)),
                ("matte_combination", PropertyValue::Enum("screen".into())),
                ("matte_channel", PropertyValue::Enum("alpha".into())),
                ("matte_blur", PropertyValue::Float(options.feather_radius)),
                (
                    "match_color",
                    PropertyValue::Color(Color { r: 0.15, g: 0.22, b: 0.31, a: 1.0 }),
                ),
                ("match_tolerance", PropertyValue::Float(0.09)),
                ("match_softness", PropertyValue::Float(0.18)),
                (
                    "matte_source",
                    PropertyValue::VisualSource(layer_reference.unwrap()),
                ),
            ] {
                effect
                    .set_static_value_by_parameter(&kind.parameter_id(name).unwrap(), value)
                    .unwrap();
            }
            if preview_window {
                for (name, value) in [
                    ("view", PropertyValue::Enum("preview".into())),
                    ("preview_center", PropertyValue::Vec2([27.25, 32.0].into())),
                    ("preview_width", PropertyValue::Float(50.0)),
                    ("preview_height", PropertyValue::Float(50.0)),
                ] {
                    effect
                        .set_static_value_by_parameter(&kind.parameter_id(name).unwrap(), value)
                        .unwrap();
                }
            }
            if samples {
                effect
                    .set_static_value_by_parameter(
                        &kind.parameter_id("view").unwrap(),
                        PropertyValue::Enum("samples".into()),
                    )
                    .unwrap();
            }
        }
        clip.add_effect_node(effect);
    }
    sequence.video_tracks[0].add_clip(forward).unwrap();
    sequence.video_tracks[0].add_clip(reverse).unwrap();
    let timeline = TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        media: dependencies,
        color_environment: Default::default(),
        sound_timecodes: Default::default(),
        prepared_execution: None,
        range: TimelineExportRange::EntireSequence,
    };
    let render = |session: &mut ExportVisualRenderSession, frame, allow_gpu| {
        session.resource_policy.opportunistic_gpu_acceleration = allow_gpu;
        let mut render_context = ExportFrameRenderContext {
            media: &timeline.media,
            color_environment: &timeline.color_environment,
            alpha_mode: ExportAlphaMode::Preserve,
            delivery_pixels: ExportDeliveryPixelContract::unmodified(
                ExportFrameContract::FloatMasterRgba32,
            ),
            input_color_counts: None,
            stage_diagnostics: None,
            composite_diagnostics: None,
            export_diagnostics: None,
            visual_session: session,
            cancellation: &cancellation,
        };
        let mut working = None;
        render_sequence_frame_into(
            &timeline,
            &mut render_context,
            &timeline.sequence,
            frame,
            resolution,
            context.clone(),
            SequenceRenderTarget::Working(&mut working),
        )
        .unwrap();
        working.unwrap()
    };
    let gpu = verify_gpu.then(GpuVisualExecutionGuard::activate);
    if matched {
        let original = first_decode.as_ref().unwrap().cpu_frame().unwrap();
        let rendered = render(&mut session, 4, false);
        let output = rendered.rgba_f32();
        let input = original.rgba_f32();
        assert!(output
            .data
            .iter()
            .zip(input.data.iter())
            .any(|(a, b)| (a[0] - b[0]).abs() > 1.0e-4));
        assert!(output.data.iter().zip(input.data.iter()).all(|(a, b)| a[3] == b[3]));
    }
    let mut fixed_sample_pixels = None;
    for frame in [0, 8, 12, 3, 19] {
        let rendered = render(&mut session, frame, false);
        assert_eq!(rendered.rgba_f32().data.len(), 64 * 64);
        assert!(rendered.rgba_f32().data.iter().flatten().all(|sample| sample.is_finite()));
        if preview_window {
            assert_eq!(rendered.rgba_f32().data[7 * 64 + 30], [1.0; 4]);
        }
        if samples {
            let window = automatic.windows[0];
            let [x, y] = window.origin;
            assert_eq!(rendered.rgba_f32().data[(y * 64 + x) as usize], [1.0; 4]);
            if let Some(reference) = &fixed_sample_pixels {
                assert_eq!(&rendered.rgba_f32().data, reference);
            } else {
                let original = first_decode.as_ref().unwrap().cpu_frame().unwrap();
                let interior = ((y + 1) * 64 + x + 1) as usize;
                assert_eq!(
                    rendered.rgba_f32().data[interior],
                    original.rgba_f32().data[interior]
                );
                fixed_sample_pixels = Some(rendered.rgba_f32().data.clone());
            }
        }
        if gpu.is_some() {
            let before = session.visual_diagnostics();
            let device = render(&mut session, frame, true);
            let after = session.visual_diagnostics();
            assert_eq!(
                after.temporal_gpu_schedules - before.temporal_gpu_schedules,
                1
            );
            if samples {
                assert_eq!(
                    after.temporal_gpu_dispatches - before.temporal_gpu_dispatches,
                    1
                );
            } else if let Some(protection) = protection {
                assert_eq!(
                    after.temporal_gpu_dispatches - before.temporal_gpu_dispatches,
                    6 + u64::from(protection.feather_radius > 0.0 && !protection.view_matte)
                        + u64::from(authored_denoise)
                        + u64::from(preview_window && frame < 12)
                );
            }
            assert_eq!(
                after.temporal_gpu_readbacks - before.temporal_gpu_readbacks,
                1
            );
            assert_eq!(
                after.temporal_gpu_cpu_fallbacks,
                before.temporal_gpu_cpu_fallbacks
            );
            let actual = device.rgba_f32();
            let reference = rendered.rgba_f32();
            assert_eq!(actual.data.len(), reference.data.len());
            let mut maximum = 0.0_f32;
            for (a, b) in actual.data.iter().flatten().zip(reference.data.iter().flatten()) {
                let error = (a - b).abs();
                assert!(error.is_finite());
                maximum = maximum.max(error);
            }
            eprintln!("Asset grain Export frame {frame}: one GPU schedule and readback, max Float32 error {maximum:.9e}");
            assert!(maximum <= 1.0e-4);
        }
    }
}

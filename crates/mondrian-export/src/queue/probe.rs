//! Offline frame adapter for a certified Clip-stage read. No delivery job,
//! frame packing, timeline composition or live Preview state is involved.
use super::*;
use mondrian_renderer::effect_sampling::PreparedProbeInput;
use std::collections::BTreeSet;

/// Original picture dependencies and optional recording-clock facts from
/// the authoring host. Only selected titles can demand sound metadata.
pub struct OfflinePictureSources {
    /// Asset bindings captured from the authoritative media library.
    pub media: HashMap<AssetId, crate::preset::ExportMediaDependency>,
    /// Audio recording timestamps referenced by title metadata.
    pub sound_timecodes:
        HashMap<AssetId, HashMap<AudioSourceComponentId, mondrian_core::AudioSourceTimecode>>,
}

/// Materialize one source-local prefix through the regular offline visual
/// session. This is deliberately not a queue submission. The supplied frame
/// time is only the enclosing grid cell. The stage retains exact Clip time.
pub fn render_probe_input(
    probe: PreparedProbeInput<'_>,
    sequences: &[mondrian_timeline::Sequence],
    environment: &mondrian_core::ProjectColorEnvironment,
    mut policy: ExportExecutionResourcePolicy,
    generation: u64,
    resolve: impl FnOnce(
        &BTreeSet<AssetId>,
        &BTreeSet<(AssetId, AudioSourceComponentId)>,
    ) -> Result<OfflinePictureSources, String>,
) -> Result<CpuColorFrame, String> {
    let check = || {
        if probe.cancellation.is_canceled() {
            Err("sampling canceled".to_owned())
        } else {
            Ok(())
        }
    };
    check()?;
    let owner = probe.sequence;
    let color = owner
        .settings
        .root_program_color_context(environment)
        .map_err(|e| e.to_string())?;
    if color.engine() != &probe.request.color.engine
        || color.working_color_space() != probe.request.color.working_color_space
        || owner.settings.color.input.auto_tone_map_media != probe.request.color.input_tone_map
    {
        return Err("probe color interpretation changed".into());
    }
    let position = probe
        .request
        .sequence_time
        .to_frame_position(owner.settings.frame_rate, FrameRounding::Floor)
        .map_err(|e| e.to_string())?;
    let range = crate::TimelineExportRange::WorkArea {
        start_frame: position.frame,
        end_frame_exclusive: position.frame.checked_add(1).ok_or("probe frame overflow")?,
    };
    let dependencies = probe.dependencies(sequences)?;
    check()?;
    let mut visual = PreparedTimelineVisualSnapshot::from_closure(
        dependencies,
        range.resolve(owner).map_err(|e| e.to_string())?,
    );
    if visual.program_count() > policy.visual_program_entries
        || visual.retained_bytes() > policy.visual_program_bytes
    {
        return Err("probe visual dependencies exceed the program grant".into());
    }
    let sources = resolve(visual.media_asset_ids(), visual.sound_timecode_components())?;
    check()?;
    if sources.media.len() != visual.media_asset_ids().len()
        || visual.media_asset_ids().iter().any(|id| !sources.media.contains_key(id))
    {
        return Err("probe media bindings do not match the selected stage".into());
    }
    if let Some(primary) = &probe.request.media {
        let source = primary.input.source;
        let binding = sources.media.get(&source.asset).ok_or("missing primary probe media")?;
        if binding.source_fingerprint != source.media
            || binding.video_stream_index != Some(source.video_stream)
            || binding.path != primary.path
            || binding.source_resolution != Some(probe.raster)
        {
            return Err("primary probe media changed during admission".into());
        }
    }
    // Keep the stage-specific capability private. Its dependency set cannot
    // authorize a full frame or another operation on the same sequence.
    let mut timeline = TimelineExportSnapshot::unprepared(
        environment.clone(),
        owner.clone(),
        sequences
            .iter()
            .filter(|s| s.id != owner.id && visual.sequence_ids().contains(&s.id))
            .cloned()
            .collect(),
        sources.media,
        range,
    );
    timeline.sound_timecodes = sources.sound_timecodes;
    validate_snapshot_media_revisions(&timeline)?;
    visual.freeze_title_fonts(policy.title_font_bytes).map_err(|e| e.to_string())?;
    let grant = &mut policy.cpu_composite_working_set;
    grant.max_active_bytes = grant.max_active_bytes.min(probe.request.grant.max_active_bytes);
    grant.max_retained_scratch_bytes = grant
        .max_retained_scratch_bytes
        .min(probe.request.grant.max_retained_scratch_bytes);
    policy.opportunistic_gpu_acceleration = false;
    let mut session =
        ExportVisualRenderSession::for_execution_generation(generation, policy, &visual)?;
    session.composite_scratch.bind_effect_execution_generation(generation);
    check()?;
    let closure = prepare_export_visual_frame_closure(
        &timeline,
        &mut session,
        probe.cancellation,
        &timeline.sequence,
        position,
        probe.raster,
        color,
        TimelineVisualExecutionIntent::Export,
        Some(probe.input),
        None,
    )?;
    // No warm-up is implied by a one-shot read. Never measure a partial
    // heterogeneous plan or ask a sequential processor for a cold frame.
    if closure.nodes().iter().any(|node| {
        !node.evaluation().payload().heterogeneous.is_empty()
            || mondrian_renderer::timeline_plan_requires_continuity(node.evaluation().plan())
    }) {
        return Err("probe requires a continuous or heterogeneous visual session".into());
    }
    if let Some(primary) = &probe.request.media {
        let root = export_visual_node(&closure, closure.root())?;
        let [TimelineRenderPlanElement::Media(media)] =
            root.evaluation().plan().elements.as_slice()
        else {
            return Err("probe lost its source-local media plan".into());
        };
        let (_, decode) = prepare_export_media_decode(
            &timeline.media,
            media,
            None,
            root.color_context(),
            None,
            ExportDecodedSourceRoute::CpuWorking,
        )?;
        if decode.asset_id != primary.input.source.asset
            || decode.source_color != primary.input.color
            || decode.alpha_interpretation != primary.input.alpha
            || decode.picture_geometry != primary.picture
        {
            return Err("primary probe interpretation changed during admission".into());
        }
    }
    admit_ordered_export_media(&closure, &timeline.media, &session.composite_scratch)?;
    let mut context = ExportFrameRenderContext {
        media: &timeline.media,
        color_environment: environment,
        alpha_mode: ExportAlphaMode::Preserve,
        delivery_pixels: ExportDeliveryPixelContract::unmodified(
            ExportFrameContract::from_bit_depth(owner.settings.delivery.bit_depth),
        ),
        input_color_counts: None,
        stage_diagnostics: None,
        composite_diagnostics: None,
        export_diagnostics: None,
        visual_session: &mut session,
        cancellation: probe.cancellation,
    };
    let frame = stage_input::render_cpu(&timeline, &mut context, &closure)?;
    check()?;
    validate_snapshot_media_revisions(&timeline)?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{Color, PropertyValue, VisualSourceReference};
    use mondrian_effects::{instantiate_effect_node, EffectType};
    use mondrian_renderer::{
        clip_motion::AnalysisMediaInput,
        effect_sampling::{EffectInputProbe, ProbeMedia},
        TimelineCpuWorkingSetGrant,
    };
    use mondrian_timeline::{Clip, Sequence};

    fn matte(reference: VisualSourceReference) -> mondrian_effects::EffectNode {
        let mut matte = instantiate_effect_node(EffectType::SetMatte).unwrap();
        matte
            .set_static_value_by_parameter(
                &EffectType::SetMatte.parameter_id("matte_source").unwrap(),
                PropertyValue::VisualSource(reference),
            )
            .unwrap();
        matte
    }

    fn request(sequence: &Sequence, clip: &Clip, id: mondrian_core::EffectId) -> EffectInputProbe {
        EffectInputProbe {
            clip: clip.id,
            effect: id,
            sequence_time: TimelineTime::ZERO,
            position: [0.5; 2],
            media: None,
            color: sequence
                .settings
                .root_program_color_context(&Default::default())
                .unwrap()
                .media_input(sequence.settings.color.input.auto_tone_map_media),
            grant: TimelineCpuWorkingSetGrant::unbounded(),
        }
    }

    #[test]
    fn qualifier_probe_freezes_only_the_input_and_rejects_changed_assets() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("mask.ppm");
        std::fs::write(&path, b"P6\n1 1\n255\n\0\xff\0").unwrap();
        let asset = AssetId::new();
        let dependency = super::super::tests::test_media_dependency(
            path.clone(),
            None,
            Default::default(),
            None,
        );
        let mut sequence = Sequence::new("stage probe");
        sequence.settings.resolution = Resolution { width: 16, height: 16 };
        let mut clip = Clip::new_solid_color(
            AssetId::new(),
            Color::BLACK,
            TimelineTime::ZERO,
            TimelineTime::ONE,
        )
        .unwrap();
        clip.add_effect_node(matte(VisualSourceReference::Asset {
            asset_id: asset,
            retime: Default::default(),
        }));
        clip.add_effect_node(instantiate_effect_node(EffectType::Invert).unwrap());
        let key = instantiate_effect_node(EffectType::Qualifier).unwrap();
        let probe = request(&sequence, &clip, key.id);
        clip.add_effect_node(key);
        clip.add_effect_node(matte(VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: Default::default(),
        }));
        clip.add_effect_node(instantiate_effect_node(EffectType::Invert).unwrap());
        sequence.video_tracks[1].add_clip(clip).unwrap();
        sequence.video_tracks[0]
            .add_clip(Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).unwrap())
            .unwrap();
        let sample = |policy| {
            probe.sample_segment_with(
                &sequence,
                &ExecutionCancellationToken::new(),
                probe.position,
                |input| {
                    render_probe_input(input, &[], &Default::default(), policy, 1, |ids, _| {
                        assert_eq!(ids, &BTreeSet::from([asset]));
                        Ok(OfflinePictureSources {
                            media: HashMap::from([(asset, dependency.clone())]),
                            sound_timecodes: HashMap::new(),
                        })
                    })
                },
            )
        };
        assert_eq!(sample(Default::default()).unwrap(), vec![[1.; 3]]);
        let mut denied = ExportExecutionResourcePolicy::default();
        denied.cpu_composite_working_set.max_active_bytes = 1;
        assert!(sample(denied).is_err());
        std::fs::write(path, b"changed source revision").unwrap();
        assert!(sample(Default::default()).unwrap_err().contains("revision changed"));
    }

    #[test]
    fn qualifier_probe_replays_media_history_with_each_sequence_matte_sample() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("source.ppm");
        let mut image = b"P6\n16 16\n255\n".to_vec();
        image.extend([255u8, 0, 0].repeat(16 * 16));
        std::fs::write(&path, image).unwrap();
        let asset = AssetId::new();
        let mut dependency = super::super::tests::test_media_dependency(
            path.clone(),
            None,
            Default::default(),
            None,
        );
        let grid = Resolution { width: 16, height: 16 };
        dependency.source_resolution = Some(grid);
        let mut child = Sequence::new("matte");
        child.settings.resolution = grid;
        child.settings.frame_rate = Rational::new(8, 1);
        let half = TimelineTime::new(1, 2).unwrap();
        for (start, color) in [
            (TimelineTime::ZERO, Color::WHITE),
            (half, Color::TRANSPARENT),
        ] {
            child.video_tracks[0]
                .add_clip(Clip::new_solid_color(AssetId::new(), color, start, half).unwrap())
                .unwrap();
        }
        let mut sequence = Sequence::new("media history");
        sequence.settings.resolution = grid;
        sequence.settings.frame_rate = child.settings.frame_rate;
        let mut clip = Clip::new_still_image(asset, TimelineTime::ZERO, TimelineTime::ONE).unwrap();
        clip.add_effect_node(matte(VisualSourceReference::Sequence {
            sequence_id: child.id,
            retime: Default::default(),
        }));
        let mut echo = instantiate_effect_node(EffectType::Echo).unwrap();
        for (field, value) in [
            ("echo_time", PropertyValue::Float(-0.25)),
            ("operator", PropertyValue::Enum("normal".into())),
            ("starting_intensity", PropertyValue::Float(0.5)),
        ] {
            echo.set_static_value_by_parameter(
                &EffectType::Echo.parameter_id(field).unwrap(),
                value,
            )
            .unwrap();
        }
        clip.add_effect_node(echo);
        let key = instantiate_effect_node(EffectType::Qualifier).unwrap();
        let mut probe = request(&sequence, &clip, key.id);
        clip.add_effect_node(key);
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let media = HashMap::from([(asset, dependency.clone())]);
        let source = resolve_export_source_preparation(
            ExportSourcePreparationRequest {
                asset_id: asset,
                color_space_override: None,
                auto_tone_map: probe.color.input_tone_map,
                dependency: &dependency,
                input_video_range: resolve_export_input_video_range(
                    &media,
                    asset,
                    dependency.interpretation,
                ),
                color_context: &sequence
                    .settings
                    .root_program_color_context(&Default::default())
                    .unwrap(),
                route: ExportDecodedSourceRoute::CpuWorking,
            },
            None,
        )
        .unwrap();
        probe.media = Some(ProbeMedia {
            input: AnalysisMediaInput {
                source: mondrian_effects::tracking::AnalysisSource {
                    asset,
                    video_stream: 0,
                    media: dependency.source_fingerprint,
                },
                color: source.source_contract,
                alpha: AlphaInterpretation::Auto,
                engine: probe.color.engine.clone(),
                working_space: probe.color.working_color_space,
                tone_map: probe.color.input_tone_map,
            },
            // The probe and decoder must share the captured scan identity.
            // Square pixels alone do not prove progressive scan.
            picture: ResolvedPictureGeometry::resolve(
                grid,
                dependency.picture.unwrap(),
                None,
                None,
            )
            .unwrap(),
            path,
        });
        for (time, expected_alpha) in [
            (half, 0.5),
            (TimelineTime::new(1, 4).unwrap(), 1.),
            (half, 0.5),
        ] {
            probe.sequence_time = time;
            let mut measured = false;
            let rgb = probe
                .sample_segment_with(
                    &sequence,
                    &ExecutionCancellationToken::new(),
                    probe.position,
                    |input| {
                        let output = render_probe_input(
                            input,
                            std::slice::from_ref(&child),
                            &Default::default(),
                            Default::default(),
                            1,
                            |ids, _| {
                                assert_eq!(ids, &BTreeSet::from([asset]));
                                Ok(OfflinePictureSources {
                                    media: HashMap::from([(asset, dependency.clone())]),
                                    sound_timecodes: HashMap::new(),
                                })
                            },
                        )?;
                        let pixel = output.rgba_f32().data[0];
                        assert!(
                            (pixel[3] - expected_alpha).abs() < 1e-6,
                            "{time:?} {pixel:?}"
                        );
                        measured = true;
                        Ok(output)
                    },
                )
                .unwrap();
            assert!(measured);
            assert_eq!(rgb.len(), 1);
            assert!(rgb[0][0] > 0.5 && rgb[0][0] > rgb[0][1], "{rgb:?}");
        }
        probe.media.as_mut().unwrap().picture = ResolvedPictureGeometry::square(grid).unwrap();
        let changed = probe.sample_segment_with(
            &sequence,
            &ExecutionCancellationToken::new(),
            probe.position,
            |input| {
                render_probe_input(
                    input,
                    std::slice::from_ref(&child),
                    &Default::default(),
                    Default::default(),
                    1,
                    |_, _| {
                        Ok(OfflinePictureSources {
                            media: HashMap::from([(asset, dependency.clone())]),
                            sound_timecodes: HashMap::new(),
                        })
                    },
                )
            },
        );
        assert!(changed.unwrap_err().contains("primary probe interpretation changed"));
    }
}

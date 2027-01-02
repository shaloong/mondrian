use super::*;
use mondrian_core::PropertyValue;

// Point tracking can use a small patch. A projective surface also needs
// features near all four corners. Give both clips the same physical media
// and exact grid so the expected corner displacement is unambiguous.
fn motion_fixture(kind: EffectType) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    for index in 0..4u32 {
        let ppm = if kind == EffectType::CameraTracker {
            let mut ppm = b"P6\n256 160\n255\n".to_vec();
            let mut plane = vec![[0u8; 3]; 256 * 160];
            for i in 0..24usize {
                let x = 38 + 38 * (i % 6) - (2 + (i * 5) % 9) * index as usize;
                let y = 20 + 38 * (i / 6);
                for v in 0..15 {
                    for u in 0..15 {
                        let t = (u * 39 + v * 57 + u * v * 17 + i * 79 + i * u * 51) as u8;
                        plane[(y + v - 7) * 256 + x + u - 7] = [t; 3];
                    }
                }
            }
            ppm.extend_from_slice(plane.as_flattened());
            ppm
        } else {
            let mut ppm = b"P6\n160 96\n255\n".to_vec();
            for y in 0..96u32 {
                for x in 0..160u32 {
                    let x = x.wrapping_sub(index * 3);
                    let hash = x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b);
                    let hash = (hash ^ (hash >> 16)).wrapping_mul(0x7feb_352d);
                    ppm.extend([hash as u8; 3]);
                }
            }
            ppm
        };
        std::fs::write(root.path().join(format!("frame{index:02}.ppm")), ppm).unwrap();
    }
    let path = root.path().join("motion.mkv");
    let filter = concat!(
        "scale=out_range=tv,format=yuv420p,",
        "setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709"
    );
    let status = mondrian_media::ffmpeg_command()
        .unwrap()
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-framerate",
            "10",
            "-i",
        ])
        .arg(root.path().join("frame%02d.ppm"))
        .args(["-c:v", "ffv1", "-vf", filter])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    Fixture::from_video(
        root,
        std::fs::canonicalize(path).unwrap(),
        kind,
        TimelineTime::new(4, 10).unwrap(),
    )
}

#[test]
fn clip_analysis_runs_all_motion_kinds_through_the_same_cancel_publish_and_undo_path() {
    for kind in [
        EffectType::AutoReframe,
        EffectType::PlanarTracker,
        EffectType::RollingShutterRepair,
        EffectType::SphericalStabilizer,
    ] {
        let mut f = motion_fixture(kind.clone());
        let (source, effect) = (f.source, f.tracker);
        let original = f.state.active_sequence().unwrap().revision;
        assert_eq!(f.status(), ClipAnalysisStatus::Required);
        assert!(f.state.can_analyze_motion(source, effect));
        f.state.start_motion_analysis(source, effect).unwrap();
        assert!(!f.state.can_analyze_motion(source, effect));
        assert!(f.state.can_cancel_motion(source, effect));
        assert!(!f.state.can_analyze_point_tracking());
        assert!(f.state.cancel_point_tracking(source, effect).is_err());
        assert!(matches!(
            f.status(),
            ClipAnalysisStatus::Analyzing { total: 4, .. }
        ));
        f.wait_finished();
        f.state.cancel_motion_analysis(source, effect).unwrap();
        assert!(!f.state.can_cancel_motion(source, effect));
        assert_eq!(f.settle(), ClipAnalysisStatus::Canceled);
        assert_eq!(f.state.active_sequence().unwrap().revision, original);
        assert!(!ClipAnalysisRecord::has_record(f.effect()));

        f.state.start_motion_analysis(source, effect).unwrap();
        assert_eq!(f.settle(), ClipAnalysisStatus::Saved, "{kind:?}");
        let record = ClipAnalysisRecord::from_effect(f.effect()).unwrap().unwrap();
        let sequence = f.state.active_sequence().unwrap();
        let capture = f
            .state
            .analysis_input(
                sequence,
                Target {
                    clip: source,
                    effect,
                    kind: Kind::motion(&kind).unwrap(),
                },
                false,
            )
            .unwrap()
            .motion_capture()
            .unwrap();
        record.validate_for(&capture).unwrap();
        assert!(f.state.undo_timeline().unwrap());
        assert_eq!(f.status(), ClipAnalysisStatus::Required);
        assert!(f.state.redo_timeline().unwrap());
        let reopened: Sequence = serde_json::from_slice(
            &serde_json::to_vec(f.state.active_sequence().unwrap()).unwrap(),
        )
        .unwrap();
        f.state.test_set_sequence(Some(reopened));
        assert_eq!(f.status(), ClipAnalysisStatus::Saved);
        ClipAnalysisRecord::from_effect(f.effect())
            .unwrap()
            .unwrap()
            .validate_for(&capture)
            .unwrap();
    }
}

#[test]
fn motion_analysis_rejects_changed_controls_and_new_source_locks_before_publication() {
    let mut f = motion_fixture(EffectType::AutoReframe);
    let (source, effect) = (f.source, f.tracker);
    let id = f.state.active_sequence().unwrap().id;
    for lock in [false, true] {
        f.state.start_motion_analysis(source, effect).unwrap();
        f.wait_finished();
        f.state
            .commit_sequence_edit(id, "Edit motion input", |sequence| {
                if lock {
                    sequence.video_tracks[0].is_locked = true
                } else {
                    let p = EffectType::AutoReframe.parameter_id("sensitivity").unwrap();
                    let node = &mut sequence.find_clip_mut(source).unwrap().effects[0];
                    node.set_static_value_by_parameter(&p, PropertyValue::Float(7.))?;
                }
                Ok(())
            })
            .unwrap();
        let revision = f.state.active_sequence().unwrap().revision;
        if lock {
            assert!(!f.state.can_analyze_motion(source, effect))
        }
        assert!(matches!(f.settle(), ClipAnalysisStatus::Failed(_)));
        assert!(!ClipAnalysisRecord::has_record(f.effect()));
        assert_eq!(f.state.active_sequence().unwrap().revision, revision);
        assert!(f.state.undo_timeline().unwrap());
    }
}

#[test]
fn planar_analysis_bakes_real_corner_animation_in_a_single_undoable_edit() {
    let mut f = motion_fixture(EffectType::PlanarTracker);
    let (source, effect, target) = (f.source, f.tracker, f.target);
    assert!(!f.state.can_bake_planar_track(source, effect, target));
    f.state.start_motion_analysis(source, effect).unwrap();
    assert_eq!(f.settle(), ClipAnalysisStatus::Saved);
    assert!(f.state.can_bake_planar_track(source, effect, target));
    assert!(!f.state.can_bake_planar_track(source, effect, source));
    let before = f.state.active_sequence().unwrap().clone();
    assert!(f.state.bake_planar_track(source, effect, target).unwrap());
    assert!(
        matches!(f.state.status_hint(), Some((message, false)) if message.id == "status-planar-track-baked")
    );
    let after = f.state.active_sequence().unwrap().clone();
    assert_eq!(before.find_clip(source), after.find_clip(source));
    let pin = &after.find_clip(target).unwrap().effects[0];
    assert_eq!(pin.effect_type, EffectType::CornerPin);
    let p = EffectType::CornerPin.parameter_id("top_left_x").unwrap();
    for n in 0..4 {
        let value = pin.evaluate_f32_parameter(&p, TimelineTime::new(n, 10).unwrap(), f32::NAN);
        assert!(
            (value * 159. - 3. * n as f32).abs() < 0.5,
            "frame {n}: {value}"
        );
    }
    assert!(f.state.undo_timeline().unwrap());
    assert!(f.state.active_sequence().unwrap().author_state_eq_ignoring_revision(&before));
    assert!(f.state.redo_timeline().unwrap());
    assert!(f.state.active_sequence().unwrap().author_state_eq_ignoring_revision(&after));
}

#[test]
fn clip_analysis_checks_original_media_before_ordered_and_proxy_playback() {
    use crate::app::{
        preview_media_source::PreviewMediaSourceOutcome,
        preview_timeline_execution::{collect_preview_timeline_media_demands, TimelineMediaAccess},
    };
    let mut f = motion_fixture(EffectType::RollingShutterRepair);
    f.state.start_motion_analysis(f.source, f.tracker).unwrap();
    assert_eq!(f.settle(), ClipAnalysisStatus::Saved);
    let mut sequence = f.state.active_sequence().unwrap().clone();
    let source = sequence.find_clip_mut(f.source).unwrap();
    let parameter = EffectType::RollingShutterRepair.parameter_id("rate").unwrap();
    source.effects[0]
        .set_static_value_by_parameter(&parameter, PropertyValue::Float(0.))
        .unwrap();
    let asset = f
        .state
        .asset_library()
        .unwrap()
        .get_asset(source.media_asset_id().unwrap())
        .unwrap()
        .unwrap();
    let snapshot = f.state.preview_execution_snapshot(Instant::now());
    let author = snapshot.authoring().unwrap();
    let resolve =
        |request: &crate::app::preview_timeline_execution::PreviewTimelineMediaRequest, access| {
            request.resolve_source(
                &asset,
                author.proxy().config(),
                Default::default(),
                mondrian_media::PreviewRepresentationQuality::Full,
                access,
            )
        };
    let requests = collect_preview_timeline_media_demands(
        &sequence,
        &[],
        0,
        sequence.settings.resolution,
        mondrian_playback::PreviewResolutionScale::Full,
        sequence
            .settings
            .root_program_color_context(f.state.project_color_environment())
            .unwrap(),
    )
    .unwrap();
    let request = requests
        .iter()
        .find(|r| !r.analysis_sources.is_empty())
        .expect("identity frame still binds the analysis");
    let access = || {
        [
            TimelineMediaAccess::Ordered,
            TimelineMediaAccess::Viewer {
                prefer_proxy: true,
                request_missing_proxy_generation: false,
                force_cpu: true,
            },
        ]
    };
    for mode in access() {
        assert!(matches!(
            resolve(request, mode),
            Ok(PreviewMediaSourceOutcome::Ready(_))
        ));
    }
    let mut changed = request.clone();
    changed.picture_overrides.pixel_aspect_ratio =
        Some(mondrian_core::timeline_data::PixelAspectRatio::Anamorphic2x);
    let mut altered = request.clone();
    altered.input_color.input_tone_map = !altered.input_color.input_tone_map;
    for wrong in [&changed, &altered] {
        for mode in access() {
            let error = resolve(wrong, mode).unwrap_err();
            assert!(error.detail().contains("motion analysis"), "{error:?}");
        }
    }
}

#[test]
fn camera_tracker_real_media_bakes_verified_scene_poses_and_undo_preserves_evidence() {
    let mut f = motion_fixture(EffectType::CameraTracker);
    let (clip, effect) = (f.source, f.tracker);
    let id = f.state.active_sequence().unwrap().id;
    assert!(!f.state.can_bake_camera(clip, effect));
    assert!(f.state.start_motion_analysis(clip, effect).is_err());
    f.state
        .commit_sequence_edit(id, "Set calibrated camera", |sequence| {
            let node = &mut sequence.find_clip_mut(clip).unwrap().effects[0];
            for (key, value) in [
                ("horizontal_fov", PropertyValue::Float(65.23849)),
                ("shot_type", PropertyValue::Enum("slow".into())),
                ("render_points", PropertyValue::Bool(true)),
            ] {
                node.set_static_value_by_parameter(
                    &EffectType::CameraTracker.parameter_id(key).expect("known camera control"),
                    value,
                )?;
            }
            Ok(())
        })
        .unwrap();
    f.state.start_motion_analysis(clip, effect).unwrap();
    assert_eq!(f.settle(), ClipAnalysisStatus::Saved);
    assert!(f.state.can_bake_camera(clip, effect));
    assert!(f.state.active_sequence().unwrap().scene_camera.is_default());
    f.state.bake_camera(clip, effect).unwrap();
    let scene = &f.state.active_sequence().unwrap().scene_camera;
    assert!(scene.is_solved());
    assert_eq!(scene.sample_count(), 4);
    let last = scene.sample_at(TimelineTime::new(3, 10).unwrap());
    assert!(last.position.unwrap()[0] > 0.9);
    assert!(last.ground.is_none());
    let reopened: Sequence =
        serde_json::from_slice(&serde_json::to_vec(f.state.active_sequence().unwrap()).unwrap())
            .unwrap();
    assert_eq!(reopened.scene_camera, *scene);
    assert!(f.state.undo_timeline().unwrap());
    assert!(f.state.active_sequence().unwrap().scene_camera.is_default());
    assert!(ClipAnalysisRecord::has_record(f.effect()));
    std::fs::write(&f.video, b"changed").unwrap();
    assert!(f.state.bake_camera(clip, effect).is_err());
    assert!(f.state.active_sequence().unwrap().scene_camera.is_default());
}

use super::*;
use crate::app::visual_tracking::generate_translation_fixture;
use mondrian_assets::{AssetLibrary, AssetMediaProbeCandidate};
use mondrian_core::{AssetId, Color, TimelineTime};
use std::time::Duration;

mod motion;

struct Fixture {
    _root: tempfile::TempDir,
    video: std::path::PathBuf,
    state: AppState,
    source: ClipId,
    tracker: EffectId,
    target: ClipId,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let video = std::fs::canonicalize(generate_translation_fixture(root.path())).unwrap();
        Self::from_video(
            root,
            video,
            EffectType::PointTracker,
            TimelineTime::new(1, 2).unwrap(),
        )
    }

    fn from_video(
        root: tempfile::TempDir,
        video: std::path::PathBuf,
        kind: EffectType,
        duration: TimelineTime,
    ) -> Self {
        let fingerprint = MediaFileFingerprint::capture(&video);
        let media = mondrian_media::probe_media_info(&video).unwrap();
        let library = AssetLibrary::open(root.path().join("library")).unwrap();
        let asset = library
            .commit_media_probe(
                AssetMediaProbeCandidate::new(video.clone(), fingerprint, media).unwrap(),
                None,
            )
            .unwrap();
        let mut sequence = Sequence::new("Clip analysis integration");
        sequence.settings.frame_rate = Rational::FPS_10;
        sequence.add_video_track();
        let clip = Clip::new(asset, TimelineTime::ZERO, duration).unwrap();
        let source = clip.id;
        let destination = if kind == EffectType::PointTracker {
            Clip::new_solid_color(AssetId::new(), Color::WHITE, TimelineTime::ZERO, duration)
                .unwrap()
        } else {
            Clip::new(asset, TimelineTime::ZERO, duration).unwrap()
        };
        let target = destination.id;
        sequence.video_tracks[0].add_clip(clip).unwrap();
        sequence.video_tracks[1].add_clip(destination).unwrap();

        let mut state = AppState::new();
        state.test_set_asset_library(Some(library));
        state.test_set_sequence(Some(sequence));
        let tracker = state.add_effect_to_clip(source, kind).unwrap();
        Self { _root: root, video, state, source, tracker, target }
    }

    fn effect(&self) -> &EffectNode {
        self.state
            .active_sequence()
            .unwrap()
            .find_clip(self.source)
            .unwrap()
            .effects
            .iter()
            .find(|node| node.id == self.tracker)
            .unwrap()
    }

    fn status(&self) -> ClipAnalysisStatus {
        if let Some(status) = self.state.motion_analysis_status(self.source, self.effect()) {
            return status;
        }
        self.state.point_tracking_status(
            self.source,
            self.tracker,
            PointTrackRecord::has_record(self.effect()),
        )
    }

    fn wait_finished(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let job = self.state.clip_analysis.active.as_ref().unwrap();
        while !job.worker.is_finished() {
            assert!(Instant::now() < deadline, "clip analysis did not terminate");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn settle(&mut self) -> ClipAnalysisStatus {
        self.wait_finished();
        assert!(self.state.poll_clip_analysis());
        assert!(!self.state.poll_clip_analysis());
        self.status()
    }

    fn target_transform(&self) -> serde_json::Value {
        let clip = self.state.active_sequence().unwrap().find_clip(self.target).unwrap();
        serde_json::to_value(&clip.transform).unwrap()
    }
}

#[test]
fn clip_analysis_cancellation_wins_a_finished_point_result_and_shutdown_joins_workers() {
    let mut fixture = Fixture::new();
    let (source, tracker) = (fixture.source, fixture.tracker);
    let original = fixture.state.active_sequence().unwrap().revision;
    assert_eq!(fixture.status(), ClipAnalysisStatus::Required);
    fixture.state.start_point_tracking(source, tracker).unwrap();
    assert!(!fixture.state.can_analyze_clip_stabilization());
    assert!(!fixture.state.can_analyze_point_tracking());
    assert!(fixture.state.cancel_clip_stabilization(source, tracker).is_err());
    assert!(matches!(
        fixture.status(),
        ClipAnalysisStatus::Analyzing { total: 5, .. }
    ));
    fixture.wait_finished();
    fixture.state.cancel_point_tracking(source, tracker).unwrap();
    assert_eq!(fixture.status(), ClipAnalysisStatus::Canceling);
    assert_eq!(fixture.settle(), ClipAnalysisStatus::Canceled);
    assert!(!PointTrackRecord::has_record(fixture.effect()));
    assert_eq!(fixture.state.active_sequence().unwrap().revision, original);

    fixture.state.start_point_tracking(source, tracker).unwrap();
    fixture
        .state
        .clip_analysis
        .finish_shutdown(Instant::now() + Duration::from_secs(30))
        .unwrap();
    assert_eq!(fixture.status(), ClipAnalysisStatus::Required);
    assert_eq!(fixture.state.active_sequence().unwrap().revision, original);
}

#[test]
fn point_tracking_revalidates_before_commit_replays_and_bakes_one_undoable_edit() {
    let mut fixture = Fixture::new();
    let (source, tracker, target) = (fixture.source, fixture.tracker, fixture.target);
    let sequence = fixture.state.active_sequence().unwrap().id;
    assert!(!fixture.state.can_bake_point_track(source, tracker, target));
    assert!(fixture.state.add_effect_to_clip(target, EffectType::PointTracker).is_err());

    fixture.state.start_point_tracking(source, tracker).unwrap();
    fixture
        .state
        .commit_sequence_edit(sequence, "Change sample grid", |sequence| {
            sequence.settings.frame_rate = Rational::FPS_25;
            Ok(())
        })
        .unwrap();
    let revision = fixture.state.active_sequence().unwrap().revision;
    assert!(matches!(fixture.settle(), ClipAnalysisStatus::Failed(_)));
    assert!(!PointTrackRecord::has_record(fixture.effect()));
    assert_eq!(fixture.state.active_sequence().unwrap().revision, revision);
    assert!(fixture.state.undo_timeline().unwrap());

    fixture.state.start_point_tracking(source, tracker).unwrap();
    assert_eq!(fixture.settle(), ClipAnalysisStatus::Saved);
    assert!(fixture.state.undo_timeline().unwrap());
    assert_eq!(fixture.status(), ClipAnalysisStatus::Required);
    assert!(fixture.state.redo_timeline().unwrap());
    let reopened: Sequence = serde_json::from_slice(
        &serde_json::to_vec(fixture.state.active_sequence().unwrap()).unwrap(),
    )
    .unwrap();
    fixture.state.test_set_sequence(Some(reopened));
    assert_eq!(fixture.status(), ClipAnalysisStatus::Saved);
    assert!(fixture.state.can_bake_point_track(source, tracker, target));
    assert!(!fixture.state.can_bake_point_track(source, tracker, source));

    let before = fixture.target_transform();
    fixture.state.bake_point_track(source, tracker, target).unwrap();
    assert!(!fixture.state.can_bake_point_track(source, tracker, target));
    assert!(matches!(
        fixture.state.status_hint(),
        Some((message, false)) if message.id == "status-point-track-baked"
    ));
    let after = fixture.target_transform();
    assert_ne!(after, before);
    let transform = &fixture.state.active_sequence().unwrap().find_clip(target).unwrap().transform;
    let a = transform.get_position(TimelineTime::ZERO);
    let b = transform.get_position(TimelineTime::new(4, 10).unwrap());
    assert!(
        b.x > a.x + 1.0,
        "expected positive translation {a:?} -> {b:?}"
    );
    assert!(fixture.state.undo_timeline().unwrap());
    assert_eq!(fixture.target_transform(), before);
    assert!(fixture.state.redo_timeline().unwrap());
    assert_eq!(fixture.target_transform(), after);
    assert!(fixture.state.undo_timeline().unwrap());

    // Even a valid saved record cannot authorize replay after file replacement.
    std::fs::write(&fixture.video, b"changed media").unwrap();
    let revision = fixture.state.active_sequence().unwrap().revision;
    assert!(fixture.state.bake_point_track(source, tracker, target).is_err());
    assert_eq!(fixture.state.active_sequence().unwrap().revision, revision);
    assert_eq!(fixture.target_transform(), before);
}

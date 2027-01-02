use super::*;
use glam::Vec2;
use mondrian_core::{
    AssetId, PictureOrientation, PictureStreamMetadata, PropertyHost, PropertyValue, Resolution,
    SampleAspectRatio,
};
use mondrian_effects::tracking::{
    trajectories::{PointSample, PointSeeds, TrackRequest},
    PointLoss,
};

fn time(t: i64) -> TimelineTime {
    TimelineTime::new(t, 300).unwrap()
}

fn fixture() -> Sequence {
    let mut seq = Sequence::new("Transfer");
    let mut source = Clip::new(AssetId::new(), time(100), time(40)).unwrap();
    source.clip_time_in = time(20);
    let mut target = Clip::new(AssetId::new(), time(90), time(50)).unwrap();
    target.clip_time_in = time(80);
    target.transform.set_position(Vec2::new(100., 40.));
    target.transform.set_scale(Vec2::new(-2., 3.));
    target.transform.set_anchor_point(Vec2::new(15., 25.));
    seq.video_tracks[0].add_clip(source).unwrap();
    seq.video_tracks[1].add_clip(target).unwrap();
    seq
}

fn picture(orientation: PictureOrientation, sar: u32) -> ResolvedPictureGeometry {
    ResolvedPictureGeometry::resolve(
        Resolution { width: 160, height: 80 },
        PictureStreamMetadata {
            orientation,
            sample_aspect_ratio: SampleAspectRatio::new(sar, 1),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap()
}

fn measured(position: [f32; 2]) -> PointMatch {
    PointMatch::Tracked { position, confidence: 1., round_trip_error_px: 0. }
}

fn tracks(reference: usize, rows: Vec<Vec<PointMatch>>) -> PointTracks {
    let samples: Vec<_> = rows
        .into_iter()
        .enumerate()
        .map(|(i, r)| PointSample {
            time: time(20 + i as i64 * 10),
            observations: r.into_boxed_slice(),
        })
        .collect();
    let request = TrackRequest {
        reference,
        seeds: PointSeeds::Automatic(samples[reference].observations.len() as u8),
        matching: Default::default(),
    };
    serde_json::from_value(
        serde_json::json!({"request":request,"raster":[64,32],"samples":samples}),
    )
    .unwrap()
}

fn request<'a>(seq: &Sequence, tracks: &'a PointTracks) -> TransferRequest<'a> {
    TransferRequest {
        source: seq.video_tracks[0].clips[0].id,
        target: seq.video_tracks[1].clips[0].id,
        tracks,
        source_picture: picture(PictureOrientation::Identity, 1),
        smoothing: 0,
    }
}

fn bake(seq: &Sequence, request: TransferRequest<'_>) -> (Clip, usize) {
    let plan = plan_transfer(seq, request).unwrap();
    assert!(plan.target.is_video_track);
    assert_eq!(plan.target.track_id, seq.video_tracks[1].id);
    assert_eq!(plan.target.clip_id, seq.video_tracks[1].clips[0].id);
    assert_eq!(plan.mutations.len(), 3);
    let mut target = seq.find_clip(plan.target.clip_id).unwrap().clone();
    for mutation in plan.mutations {
        target.apply_property_mutation(mutation).unwrap()
    }
    (target, plan.sample_count)
}

fn rotation(clip: &mut Clip, degrees: f32) {
    clip.transform
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: Transform2D::ROTATION_PATH.into(),
            value: PropertyValue::Float(degrees),
        })
        .unwrap();
}

fn close(a: Vec2, b: Vec2) {
    assert!(a.distance(b) < 1e-4, "{a:?} vs {b:?}")
}

#[test]
fn transfer_resolves_clipped_subframe_edges_and_preserves_signed_target_placement() {
    let mut seq = fixture();
    let source = &mut seq.video_tracks[0].clips[0];
    source.transform.set_position(Vec2::new(-35., 71.));
    source.transform.set_anchor_point(Vec2::new(80., 40.));
    source.transform.set_scale(Vec2::splat(2.));
    rotation(source, 90.);
    let target = &mut seq.video_tracks[1].clips[0];
    target.position = time(105);
    target.duration = time(10);
    rotation(target, 30.);
    let path = tracks(
        1,
        [0.25, 0.5, 0.75].map(|x| vec![measured([x, 0.5])]).to_vec(),
    );
    let before = seq.clone();
    let (clip, n) = bake(&seq, request(&seq, &path));
    assert_eq!(n, 3);
    assert_eq!(seq, before);
    let m = &clip.transform;
    for (t, y) in [(80, 0.), (85, 40.), (90, 80.)] {
        close(m.get_position(time(t)), Vec2::new(100., y));
        close(m.get_anchor_point(time(t)), Vec2::new(15., 25.));
        close(m.get_scale(time(t)), Vec2::new(-2., 3.));
        assert!((m.get_rotation_degrees(time(t)) - 30.).abs() < 1e-4);
    }
    let bag = m.to_property_bag();
    let property = bag.property(Transform2D::POSITION_PATH).unwrap();
    assert_eq!(property.keyframe_times(), [time(80), time(85), time(90)]);
    let ids = |index| {
        property
            .channel(index)
            .unwrap()
            .keyframes()
            .iter()
            .map(|k| k.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(0), ids(1));
    assert_ne!(ids(0)[0], ids(0)[1]);
}

#[test]
fn transfer_maps_unoriented_non_square_samples_and_holds_unmeasured_tails() {
    use PictureOrientation::*;
    let seq = fixture();
    let path = tracks(
        0,
        vec![vec![measured([0.25, 0.25])], vec![measured([0.5, 0.5])]],
    );
    for (orientation, dx, dy) in [
        (Identity, 80., 20.),
        (RotateClockwise90, -20., 80.),
        (Rotate180, -80., -20.),
        (RotateClockwise270, 20., -80.),
        (MirrorHorizontal, -80., 20.),
        (MirrorVertical, 80., -20.),
        (Transpose, 20., 80.),
        (Transverse, -20., -80.),
    ] {
        let mut req = request(&seq, &path);
        req.source_picture = picture(orientation, 2);
        let (clip, n) = bake(&seq, req);
        assert_eq!(n, 2);
        let base = Vec2::new(100., 40.);
        close(clip.transform.get_position(time(80)), base);
        close(
            clip.transform.get_position(time(95)),
            base + Vec2::new(dx, dy) * 0.5,
        );
        close(
            clip.transform.get_position(time(120)),
            base + Vec2::new(dx, dy),
        );
    }
}

fn quarter_turn() -> PointTracks {
    tracks(
        0,
        vec![
            vec![measured([0.375, 0.5]), measured([0.625, 0.5])],
            vec![measured([0.5, 0.125]), measured([0.5, 0.875])],
        ],
    )
}

#[test]
fn transfer_rotates_an_offset_around_the_feature_and_honors_reflections() {
    let mut seq = fixture();
    rotation(&mut seq.video_tracks[1].clips[0], 730.);
    let path = quarter_turn();
    for (orientation, sign) in [
        (PictureOrientation::Identity, 1.),
        (PictureOrientation::MirrorHorizontal, -1.),
    ] {
        let mut req = request(&seq, &path);
        req.source_picture = picture(orientation, 1);
        let (clip, _) = bake(&seq, req);
        let m = &clip.transform;
        close(m.get_position(time(100)), Vec2::new(80., 40. + sign * 30.));
        close(m.get_scale(time(100)), Vec2::new(-3., 4.5));
        assert!((m.get_rotation_degrees(time(100)) - (730. + sign * 90.)).abs() < 1e-4);
        assert_eq!(m.get_rotation_degrees(time(90)), 730.);
    }
}

#[test]
fn transfer_obeys_source_placement_animation_and_unwraps_full_authored_turns() {
    let mut seq = fixture();
    let source = &mut seq.video_tracks[0].clips[0];
    for (n, angle) in [(20, -360.), (30, 0.), (40, 450.)] {
        source
            .transform
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: Transform2D::ROTATION_PATH.into(),
                keyframe: Keyframe::linear(time(n), PropertyValue::Float(angle)),
            })
            .unwrap();
    }
    let path = tracks(1, vec![vec![measured([0.5, 0.5])]; 3]);
    let (clip, _) = bake(&seq, request(&seq, &path));
    let m = &clip.transform;
    for (n, angle) in [(90, -360.), (100, 0.), (110, 450.)] {
        assert!((m.get_rotation_degrees(time(n)) - angle).abs() < 1e-4);
    }
    close(m.get_position(time(110)), Vec2::new(-40., 100.));
}

#[test]
fn transfer_keeps_measured_turns_continuous_when_the_reference_is_outside_the_target() {
    let mut seq = fixture();
    let target = &mut seq.video_tracks[1].clips[0];
    target.position = time(110);
    target.duration = time(20);
    let path = tracks(
        0,
        [0., 170., 190.]
            .map(|angle: f32| {
                let (s, c) = angle.to_radians().sin_cos();
                [-1., 1.]
                    .map(|sign| measured([0.5 + sign * c * 0.125, 0.5 + sign * s * 0.25]))
                    .to_vec()
            })
            .to_vec(),
    );
    let (clip, n) = bake(&seq, request(&seq, &path));
    assert_eq!(n, 2);
    for (tick, angle) in [(80, 170.), (85, 180.), (90, 190.)] {
        assert!((clip.transform.get_rotation_degrees(time(tick)) - angle).abs() < 1e-4);
    }
}

#[test]
fn transfer_refuses_hidden_target_curves_locked_writes_loss_and_shear_atomically() {
    let path = quarter_turn();
    let mut seq = fixture();
    let req = request(&seq, &path);
    let (source, target) = (req.source, req.target);
    assert!(!can_transfer(&seq, source, source));
    seq.video_tracks[0].is_locked = true;
    assert!(can_transfer(&seq, source, target));
    seq.video_tracks[1].is_locked = true;
    assert!(!can_transfer(&seq, source, target));
    assert!(matches!(
        plan_transfer(&seq, req),
        Err(MondrianError::TrackLocked { .. })
    ));
    seq.video_tracks[1].is_locked = false;
    let lost = tracks(
        0,
        vec![
            vec![measured([0.3, 0.3])],
            vec![PointMatch::Lost(PointLoss::Occluded)],
        ],
    );
    assert!(plan_transfer(&seq, request(&seq, &lost)).is_err());
    seq.video_tracks[1].clips[0].position = time(115);
    assert!(plan_transfer(&seq, request(&seq, &path)).is_err());
    seq.video_tracks[1].clips[0].position = time(90);
    seq.video_tracks[0].clips[0].transform.set_scale(Vec2::new(3., 1.));
    rotation(&mut seq.video_tracks[1].clips[0], 45.);
    assert!(plan_transfer(&seq, request(&seq, &path)).is_err());
    seq.video_tracks[0].clips[0].transform.set_scale(Vec2::ONE);
    assert!(plan_transfer(&seq, request(&seq, &path)).is_ok());
    let clip = &mut seq.video_tracks[1].clips[0];
    clip.apply_property_mutation(PropertyMutation::SetKeyframe {
        path: Transform2D::POSITION_PATH.into(),
        keyframe: Keyframe::linear(time(100), PropertyValue::Vec2(Vec2::ONE)),
    })
    .unwrap();
    clip.apply_property_mutation(PropertyMutation::DisableAnimation {
        path: Transform2D::POSITION_PATH.into(),
        time: time(100),
    })
    .unwrap();
    let before = seq.clone();
    assert!(!can_transfer(&seq, source, target));
    assert!(plan_transfer(&seq, request(&seq, &path)).is_err());
    assert_eq!(seq, before);
}

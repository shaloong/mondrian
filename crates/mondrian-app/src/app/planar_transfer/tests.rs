use super::*;
use glam::Vec2;
use mondrian_core::{
    AssetId, PictureOrientation, PictureStreamMetadata, PropertyValue, Resolution,
    SampleAspectRatio,
};
use mondrian_effects::{instantiate_effect_node, tracking::planar::PlanarRequest};
use mondrian_timeline::clip::Transform2D;

fn time(t: i64) -> TimelineTime {
    TimelineTime::new(t, 300).unwrap()
}

fn sequence() -> Sequence {
    let mut sequence = Sequence::new("Plane");
    let mut source = Clip::new(AssetId::new(), time(100), time(40)).unwrap();
    let mut target = Clip::new(AssetId::new(), time(90), time(60)).unwrap();
    source.clip_time_in = time(20);
    target.clip_time_in = time(80);
    sequence.video_tracks[0].add_clip(source).unwrap();
    sequence.video_tracks[1].add_clip(target).unwrap();
    sequence
}

fn picture() -> ResolvedPictureGeometry {
    ResolvedPictureGeometry::square(Resolution { width: 160, height: 80 }).unwrap()
}

fn samples(mode: PlanarMode) -> PlanarTracks {
    let request = PlanarRequest { mode, ..Default::default() };
    let keys: Vec<_> = (0..4)
        .map(|step| {
            let pose: [[f32; 2]; 9] = std::array::from_fn(|i| {
                let bulge = if i == 4 && mode == PlanarMode::Mesh {
                    step as f32 / 160.
                } else {
                    0.
                };
                [
                    (i % 3) as f32 * 0.5 + step as f32 / 40. + bulge,
                    (i / 3) as f32 * 0.5,
                ]
            });
            let quality = (step != 0).then(|| {
                serde_json::json!({
                    "matched_features":24,"inlier_features":24,"inlier_ratio":1.,
                    "feature_coverage":0.6,"rms_error_px":0.18
                })
            });
            serde_json::json!({"time":time(20+10*step),"quality":quality,"pose":pose})
        })
        .collect();
    serde_json::from_value(serde_json::json!({"request":request,"raster":[160,80],"samples":keys}))
        .unwrap()
}

fn request<'a>(
    seq: &Sequence,
    tracks: &'a PlanarTracks,
    tracker: &'a EffectNode,
) -> TransferRequest<'a> {
    TransferRequest {
        source: seq.video_tracks[0].clips[0].id,
        target: seq.video_tracks[1].clips[0].id,
        source_picture: picture(),
        target_picture: picture(),
        tracks,
        tracker,
    }
}

fn pin() -> EffectNode {
    instantiate_effect_node(EffectType::CornerPin).unwrap()
}

fn tracker() -> EffectNode {
    instantiate_effect_node(EffectType::PlanarTracker).unwrap()
}

fn parameter(effect: &EffectNode, name: &str, t: i64) -> f32 {
    let id = EffectType::CornerPin.parameter_id(name).unwrap();
    effect.evaluate_f32_parameter(&id, time(t), f32::NAN)
}

#[test]
fn planar_transfer_pins_exact_centers_in_the_destination_clock_and_holds_the_endpoints() {
    let mut seq = sequence();
    let target = &mut seq.video_tracks[1].clips[0];
    target.transform.set_position(Vec2::new(10., 5.));
    seq.video_tracks[0].clips[0].transform.set_position(Vec2::new(12., 6.));
    for mode in [PlanarMode::Point, PlanarMode::Plane] {
        let before = seq.clone();
        let tracks = samples(mode);
        let plan = plan_transfer(&seq, request(&seq, &tracks, &tracker()), pin()).unwrap();
        assert_eq!(seq, before);
        assert_eq!(plan.count, 5);
        let mut clip = seq.video_tracks[1].clips[0].clone();
        clip.insert_effect_node_at(0, plan.effect);
        let reopened: EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&clip.effects[0]).unwrap()).unwrap();
        assert_eq!(reopened.effect_type, EffectType::CornerPin);
        for (n, dx) in [
            (80, 2.),
            (90, 2.),
            (95, 4.),
            (100, 6.),
            (110, 10.),
            (120, 14.),
            (130, 14.),
            (139, 14.),
        ] {
            assert!((parameter(&reopened, "top_left_x", n) * 159. - dx).abs() < 1e-4);
            assert!((parameter(&reopened, "top_left_y", n) * 79. - 1.).abs() < 1e-4);
            assert!(((parameter(&reopened, "bottom_right_x", n) - 1.) * 159. - dx).abs() < 1e-4);
        }
    }
}

#[test]
fn planar_transfer_interpolates_fractional_overlap_and_preserves_existing_target_animation() {
    let mut seq = sequence();
    let clip = &mut seq.video_tracks[1].clips[0];
    clip.position = time(105);
    clip.duration = time(17);
    for (n, x) in [(80, 1.), (97, 4.)] {
        clip.transform
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: Transform2D::POSITION_PATH.into(),
                keyframe: Keyframe::linear(time(n), PropertyValue::Vec2(Vec2::new(x, 0.))),
            })
            .unwrap();
    }
    let tracks = samples(PlanarMode::Plane);
    let before = seq.clone();
    let plan = plan_transfer(&seq, request(&seq, &tracks, &tracker()), pin()).unwrap();
    assert_eq!(plan.count, 4);
    assert_eq!(before, seq);
    assert!((parameter(&plan.effect, "top_left_x", 80) * 159. - 1.).abs() < 1e-4);
    assert!((parameter(&plan.effect, "top_left_x", 97) * 159. - 4.8).abs() < 1e-4);
}

#[test]
fn planar_transfer_aligns_oriented_and_anamorphic_inputs_in_display_space() {
    let seq = sequence();
    let tracks = samples(PlanarMode::Plane);
    let node = tracker();
    for (orientation, height, sar, offset) in [
        (PictureOrientation::Identity, 80, 2, [4., 0.]),
        (PictureOrientation::RotateClockwise90, 160, 1, [0., 2.]),
        (PictureOrientation::MirrorHorizontal, 80, 2, [-4., 0.]),
    ] {
        let mut request = request(&seq, &tracks, &node);
        request.source_picture = ResolvedPictureGeometry::resolve(
            Resolution { width: 80, height },
            PictureStreamMetadata {
                orientation,
                sample_aspect_ratio: SampleAspectRatio::new(sar, 1),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        let plan = plan_transfer(&seq, request, pin()).unwrap();
        assert!((parameter(&plan.effect, "top_right_x", 90) - 1.).abs() < 1e-6);
        assert!(parameter(&plan.effect, "top_right_y", 90).abs() < 1e-6);
        assert!((parameter(&plan.effect, "top_left_x", 100) * 159. - offset[0]).abs() < 1e-4);
        assert!((parameter(&plan.effect, "top_left_y", 100) * 79. - offset[1]).abs() < 1e-4);
    }
}

#[test]
fn planar_transfer_refuses_disjoint_locked_singular_or_collapsing_bindings() {
    let mut seq = sequence();
    let path = samples(PlanarMode::Plane);
    let source = seq.video_tracks[0].clips[0].id;
    let target = seq.video_tracks[1].clips[0].id;
    assert!(!can_transfer(&seq, source, source));
    seq.video_tracks[0].is_locked = true;
    assert!(can_transfer(&seq, source, target));
    seq.video_tracks[1].is_locked = true;
    assert!(!can_transfer(&seq, source, target));
    seq.video_tracks[1].is_locked = false;
    seq.video_tracks[1].clips[0].position = time(140);
    assert!(!can_transfer(&seq, source, target));
    seq.video_tracks[1].clips[0].position = time(100);
    seq.video_tracks[1].clips[0].transform.set_scale(Vec2::ZERO);
    assert!(plan_transfer(&seq, request(&seq, &path, &tracker()), pin()).is_err());
    let quad = [DVec2::ZERO, DVec2::X, DVec2::ONE, DVec2::Y];
    assert!(check_interval(quad, quad.map(|p| DVec2::ONE - p)).is_err());
    assert!(check_interval(quad, quad).is_ok());
}

#[test]
fn planar_transfer_rejects_an_invisible_surface_without_moving_the_destination() {
    let mut seq = sequence();
    let tracks = samples(PlanarMode::Plane);
    seq.video_tracks[1].clips[0].transform.set_position(Vec2::new(450., 0.));
    let before = seq.clone();
    let error = plan_transfer(&seq, request(&seq, &tracks, &tracker()), pin()).err().unwrap();
    assert!(error.to_string().contains("Move or scale"));
    assert_eq!(before, seq);
    // The diamond's bounding rectangle overlaps, but the surface does not.
    let nodes = std::array::from_fn(|i| {
        let p = DVec2::new((i % 3) as f64 - 1., (i / 3) as f64 - 1.) * 0.1;
        DVec2::new(p.x - p.y, p.x + p.y) + DVec2::splat(1.15)
    });
    assert!(!projection::intersects_frame(&nodes));
    assert!(projection::intersects_frame(
        &nodes.map(|p| p - DVec2::splat(0.1))
    ));
}

#[test]
fn planar_transfer_keeps_independent_interior_motion_on_a_baked_mesh() {
    use mondrian_effects::tracking::baked_mesh::BakedMesh;
    let seq = sequence();
    let path = samples(PlanarMode::Mesh);
    let mut source = tracker();
    source
        .set_static_value_by_parameter(
            &EffectType::PlanarTracker.parameter_id("mode").unwrap(),
            PropertyValue::Enum("mesh".into()),
        )
        .unwrap();
    let plan = plan_transfer(&seq, request(&seq, &path, &source), tracker()).unwrap();
    assert!(BakedMesh::is_baked(&plan.effect));
    assert_eq!(
        plan.effect
            .evaluate_enum_parameter(
                &EffectType::PlanarTracker.parameter_id("mode").unwrap(),
                time(100)
            )
            .as_deref(),
        Some("mesh")
    );
    let reopened: EffectNode =
        serde_json::from_slice(&serde_json::to_vec(&plan.effect).unwrap()).unwrap();
    let baked = BakedMesh::from_effect(&reopened).unwrap().unwrap();
    assert!(baked.grade_at(time(80)).unwrap().is_identity());
    let mid = baked.grade_at(time(105)).unwrap();
    assert_eq!(mid.source(), None);
    assert_eq!(mid.gpu_points().len(), 9);
    let p = mid.gpu_points();
    assert!(((p[4][0] - 0.5) * 160. - 7.5).abs() < 1e-4);
    assert!((p[0][0] * 160. - 6.).abs() < 1e-4);
    assert_eq!(
        baked.grade_at(time(130)).unwrap().gpu_points(),
        baked.grade_at(time(140)).unwrap().gpu_points()
    );
}

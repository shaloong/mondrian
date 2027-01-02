use super::*;

fn t(n: i64) -> TimelineTime {
    TimelineTime::new(n, 4).unwrap()
}

#[test]
fn scene_camera_keys_follow_exact_time_without_shortening_authored_turns() {
    let mut rig = SceneCamera::default();
    rig.set_manual_pose(Some(t(4)), CameraPose::default()).unwrap();
    rig.set_manual_pose(
        Some(t(8)),
        CameraPose {
            yaw: 360.,
            horizontal_fov: 50.,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rig.manual_pose(t(5)).yaw, 90.);
    let pose = rig.sample_at(t(5));
    assert_eq!(pose.horizontal_fov, 80.);
    assert!((pose.world_from_camera()[0][2] - 1.).abs() < 1e-12);
    assert_eq!(rig.manual_pose(t(0)).yaw, 0.);
    assert_eq!(rig.manual_pose(t(100)).yaw, 360.);
    assert_eq!(
        serde_json::from_slice::<SceneCamera>(&serde_json::to_vec(&rig).unwrap()).unwrap(),
        rig
    );
    assert!(rig.remove_key(t(4)));
    assert!(rig.remove_key(t(8)));
    assert_eq!(rig.manual_pose(t(5)).yaw, 360.);
}

#[test]
fn scene_camera_solve_preserves_translation_availability_and_hard_cuts() {
    let frame = |n, yaw, first| {
        let mut value = CameraPose { yaw, ..Default::default() }.sample(t(n));
        value.start_of_shot = first;
        value
    };
    let mut a = frame(0, 0., true);
    a.position = Some([1., 2., 3.]);
    let b = frame(4, 90., false);
    let c = frame(8, 180., true);
    let mut rig = SceneCamera::from_samples([a, b, c]).unwrap();
    let mid = rig.sample_at(t(2));
    assert!((mid.world_from_camera()[0][2] - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-10);
    assert_eq!(mid.position, None);
    assert_eq!(rig.sample_at(t(7)).orientation, b.orientation);
    assert_eq!(rig.sample_at(t(8)), c);
    assert_eq!(rig.sample_at(t(-1)).position, a.position);
    assert!(rig.set_manual_pose(None, CameraPose::default()).is_err());
    let wire = serde_json::to_value(&rig).unwrap();
    let mut broken = wire.clone();
    broken["samples"][1]["orientation"][1] = serde_json::json!(20.);
    assert!(serde_json::from_value::<SceneCamera>(broken).is_err());
    assert!(SceneCamera::from_samples([b, c]).is_err());
    assert!(SceneCamera::from_samples([a, b, b]).is_err());
    assert!(SceneCamera::from_samples([a, c, b]).is_err());
}

#[test]
fn sequence_without_camera_field_reopens_with_a_default_camera() {
    let seq = crate::Sequence::new("Legacy");
    let wire = serde_json::to_value(&seq).unwrap();
    assert!(wire.get("scene_camera").is_none());
    assert!(serde_json::from_value::<crate::Sequence>(wire)
        .unwrap()
        .scene_camera
        .is_default());
}

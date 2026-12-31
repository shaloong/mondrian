use super::*;
use mondrian_core::WorkingColorSpace;

fn time(n: i64) -> TimelineTime {
    TimelineTime::new(n, 24).unwrap()
}

fn sample(x: i32, y: i32, seed: u32) -> f32 {
    let mut v = (x as u32).wrapping_mul(0x6721_aa95) ^ (y as u32).wrapping_mul(0x7147_af75) ^ seed;
    v = (v ^ (v >> 16)).wrapping_mul(0x7feb_352d);
    v = (v ^ (v >> 15)).wrapping_mul(0x846c_a68b);
    ((v ^ (v >> 16)) & 255) as f32 / 255.
}

fn frame(dx: i32, dy: i32, seed: u32) -> PointTrackingFrame {
    let rgba = (0..96)
        .flat_map(|y| {
            (0..128).flat_map(move |x| {
                let v = sample(x - dx, y - dy, seed);
                [v, 0.7 * v, -0.3 * v, 1.]
            })
        })
        .collect::<Vec<_>>();
    PointTrackingFrame::from_rgba_f32(128, 96, &rgba).unwrap()
}

fn track(
    detailed: bool,
    times: &[TimelineTime],
    mut f: impl FnMut(usize) -> PointTrackingFrame,
) -> RollingMotion {
    let mut seen = vec![];
    let mut done = vec![];
    let motion = RollingMotion::analyze::<TrackingError>(
        detailed,
        times,
        |i| {
            seen.push(i);
            Ok(f(i))
        },
        || false,
        |i, n| done.push((i, n)),
    )
    .unwrap();
    assert_eq!(seen, (0..times.len()).collect::<Vec<_>>());
    assert_eq!(
        done,
        (1..=times.len()).map(|i| (i, times.len())).collect::<Vec<_>>()
    );
    motion
}

fn segment(delta: [f32; 2]) -> Segment {
    Segment::Measured(Estimate {
        center: delta,
        linear: [0., 0.],
        confidence: 1.,
        matched: 20,
        support: 20,
        local: vec![[0, 0, 255]; 20].into_boxed_slice(),
    })
}

fn synthetic(times: &[TimelineTime], segments: Vec<Segment>) -> RollingMotion {
    MotionWire {
        detailed: false,
        raster: [128, 96],
        times: times.into(),
        segments: segments.into_boxed_slice(),
    }
    .try_into()
    .unwrap()
}

fn vertex(mesh: &RollingMesh, x: u32, y: u32) -> [f32; 2] {
    mesh.offsets[(mesh.size[0] * y + x) as usize]
}

#[test]
fn rolling_tracks_real_translated_frames_and_keeps_sample_order() {
    for detailed in [false, true] {
        let run = track(detailed, &[time(0), time(1), time(2)], |i| {
            frame(3 * i as i32, 0, 0)
        });
        assert_eq!(run.raster(), [128, 96]);
        assert_eq!(run.detailed(), detailed);
        assert!(
            matches!(run.evidence(0),Some(RollingEvidence::Measured{confidence,support,..}) if confidence>0.75&&support>=8)
        );
        let mesh = run.mesh(time(1), RollingSettings::default()).unwrap().unwrap();
        let [dx, dy] = vertex(&mesh, 8, 16);
        assert!(
            (dx * 128. - 0.75).abs() < 0.04 && (dy * 96.).abs() < 0.04,
            "{dx}, {dy}"
        );
        assert_eq!(vertex(&mesh, 8, 8), [0.; 2]);
        assert_eq!(
            run,
            serde_json::from_slice(&serde_json::to_vec(&run).unwrap()).unwrap()
        );
    }
}

#[test]
fn rolling_real_cut_has_no_motion_bridge() {
    let run = track(false, &[time(0), time(1), time(2), time(3)], |i| match i {
        0 => frame(0, 0, 1),
        1 => frame(2, 0, 1),
        2 => frame(0, 0, 20),
        _ => frame(0, 3, 20),
    });
    assert_eq!(run.evidence(1), Some(RollingEvidence::Cut));
    assert!(run
        .mesh(
            TimelineTime::new(3, 48).unwrap(),
            RollingSettings::default()
        )
        .unwrap()
        .is_none());
    let before = run.mesh(time(1), RollingSettings::default()).unwrap().unwrap();
    let after = run.mesh(time(2), RollingSettings::default()).unwrap().unwrap();
    assert!(vertex(&before, 8, 0)[0] < 0.);
    assert_eq!(vertex(&before, 8, 16), [0.; 2]);
    assert_eq!(vertex(&after, 8, 0), [0.; 2]);
    assert!(vertex(&after, 8, 16)[1] > 0.);
}

#[test]
fn rolling_scan_is_source_timed_in_all_four_directions() {
    for direction in [
        ScanDirection::TopToBottom,
        ScanDirection::BottomToTop,
        ScanDirection::LeftToRight,
        ScanDirection::RightToLeft,
    ] {
        let horizontal = matches!(
            direction,
            ScanDirection::LeftToRight | ScanDirection::RightToLeft
        );
        let reverse = matches!(
            direction,
            ScanDirection::BottomToTop | ScanDirection::RightToLeft
        );
        let axis = usize::from(!horizontal);
        let sign = if reverse { -1. } else { 1. };
        let run = synthetic(&[time(0), time(1), time(2)], vec![segment([0.125; 2]); 2]);
        let mesh = run
            .mesh(
                time(1),
                RollingSettings { rate: 100., direction, ..Default::default() },
            )
            .unwrap()
            .unwrap();
        // q = p + v * (q - .5), with velocity along the scan axis.
        let expected = sign * 0.125 * 0.25 / (1. - sign * 0.125);
        let actual = vertex(&mesh, 12, 12);
        assert!((actual[axis] - expected).abs() < 1e-7);
        assert!((actual[1 - axis] - expected).abs() < 1e-7);
    }
}

#[test]
fn rolling_exact_times_support_large_offsets_and_nonuniform_frame_periods() {
    let base = 1i64 << 55;
    let t = [time(base), time(base + 1), time(base + 3)];
    let run = synthetic(&t, vec![segment([0.03125, 0.]), segment([0.0625, 0.])]);
    let mesh = run.mesh(t[1], RollingSettings::default()).unwrap().unwrap();
    // The center period is the harmonic mean of 1/24 and 2/24.
    let expected = 0.03125 * 4. / 3. * 0.25;
    assert!((vertex(&mesh, 8, 16)[0] - expected).abs() < 1e-7);
    assert!((vertex(&mesh, 8, 0)[0] + expected).abs() < 1e-7);
    assert!(run.mesh(time(base + 4), RollingSettings::default()).unwrap().is_none());
    assert!(run.mesh(time(base - 1), RollingSettings::default()).unwrap().is_none());
}

#[test]
fn rolling_detail_changes_local_motion_without_changing_camera_estimate() {
    let mut s = segment([0., 0.]);
    let Segment::Measured(m) = &mut s else {
        unreachable!()
    };
    m.local[2] = [2048, 0, 255];
    let run = synthetic(&[time(0), time(1)], vec![s]);
    assert!(run.mesh(time(0), RollingSettings::default()).unwrap().is_none());
    let local = |detail| {
        run.mesh(
            time(0),
            RollingSettings {
                method: RollingMethod::PixelMotion,
                detail,
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap()
    };
    let fine = local(100.);
    let broad = local(5.);
    assert_eq!(fine.size, [65, 65]);
    assert!(vertex(&fine, 32, 0)[0].abs() > vertex(&broad, broad.size[0] / 2, 0)[0].abs());
    assert_eq!(vertex(&fine, 32, 32), [0.; 2]);
}

#[test]
fn rolling_transparent_textures_are_not_motion_and_static_controls_are_inert() {
    let hidden = |n| {
        PointTrackingFrame::from_rgba_f32(
            48,
            48,
            &(0..48 * 48).flat_map(|i| [sample(i, n, 1), 0., 0., 0.]).collect::<Vec<_>>(),
        )
        .unwrap()
    };
    let run = track(false, &[time(0), time(1)], |i| hidden(i as i32));
    assert_eq!(run.evidence(0), Some(RollingEvidence::Insufficient));
    assert!(run.mesh(time(0), RollingSettings::default()).unwrap().is_none());
    let run = synthetic(&[time(0), time(1)], vec![segment([0.1, 0.])]);
    assert!(run
        .mesh(time(0), RollingSettings { rate: 0., ..Default::default() })
        .unwrap()
        .is_none());
    for detail in [f32::NAN, 4.99, 100.001] {
        assert!(run.mesh(time(0), RollingSettings { detail, ..Default::default() }).is_err());
    }
    let one = track(false, &[time(0)], |_| frame(0, 0, 0));
    assert!(one.mesh(time(0), RollingSettings::default()).unwrap().is_none());
}

#[test]
fn rolling_serialization_rejects_inconsistent_or_unbounded_records() {
    let run = synthetic(&[time(0), time(1)], vec![segment([0.05, 0.])]);
    for (path, bad) in [
        ("/raster/0", serde_json::json!(2049)),
        ("/times/1", serde_json::json!(time(0))),
        ("/segments/0/measured/confidence", serde_json::json!(1.1)),
        ("/segments/0/measured/local/0/0", serde_json::json!(9000)),
        ("/segments/0/measured/local", serde_json::json!([])),
        ("/segments/0/measured/support", serde_json::json!(21)),
    ] {
        let mut value = serde_json::to_value(&run).unwrap();
        *value.pointer_mut(path).unwrap() = bad;
        assert!(
            serde_json::from_value::<RollingMotion>(value).is_err(),
            "{path}"
        );
    }
}

#[test]
fn rolling_proxy_downsamples_coverage_and_honors_cancellation() {
    let source = PointTrackingFrame::from_rgba_f32(
        640,
        64,
        &(0..640 * 64)
            .flat_map(|i| {
                if i % 2 == 0 {
                    [4., -1., 0.7, 1.]
                } else {
                    [-1000., 1e20, 3., 0.]
                }
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let mut checks = 0;
    assert!(matches!(
        crate::tracking::proxy::downsample(source.clone(), false, &mut || {
            checks += 1;
            checks == 4
        }),
        Err(TrackingError::Canceled)
    ));
    let p = crate::tracking::proxy::downsample(source, false, &mut || false).unwrap();
    assert_eq!((p.width(), p.height()), (320, 32));
    assert!(p.pixels().iter().all(|v| *v == [4., -1., 0.7, 0.5]));
}

#[test]
fn rolling_invalid_input_and_cancel_never_publish_partial_records() {
    let mut loads = 0;
    let result = RollingMotion::analyze::<TrackingError>(
        false,
        &[time(1), time(1)],
        |_| {
            loads += 1;
            Ok(frame(0, 0, 0))
        },
        || false,
        |_, _| {},
    );
    assert!(result.is_err());
    assert_eq!(loads, 0);
    let result = RollingMotion::analyze::<TrackingError>(
        false,
        &[time(0), time(1)],
        |i| {
            if i == 0 {
                Ok(frame(0, 0, 0))
            } else {
                Err(TrackingError::InvalidRegion)
            }
        },
        || false,
        |_, _| {},
    );
    assert!(matches!(result, Err(TrackingError::InvalidRegion)));
    let mut checks = 0;
    let result = RollingMotion::analyze::<TrackingError>(
        false,
        &[time(0), time(1)],
        |i| Ok(frame(i as i32, 0, 0)),
        || {
            checks += 1;
            checks >= 12
        },
        |_, _| {},
    );
    assert!(matches!(result, Err(TrackingError::Canceled)));
    let result = RollingMotion::analyze::<TrackingError>(
        false,
        &[time(0), time(1)],
        |i| {
            Ok(if i == 0 {
                frame(0, 0, 0)
            } else {
                frame(0, 0, 0).with_working_space(WorkingColorSpace::AcesCg)
            })
        },
        || false,
        |_, _| {},
    );
    assert!(matches!(result, Err(TrackingError::InvalidSettings(_))));
}

#[test]
fn rolling_static_texture_and_weak_evidence_never_stitch_missing_intervals() {
    let still = track(false, &[time(0), time(1)], |_| frame(0, 0, 3));
    assert!(still.mesh(time(1), RollingSettings::default()).unwrap().is_none());
    let weak = synthetic(
        &[time(0), time(1), time(2)],
        vec![Segment::Insufficient, segment([0., 0.05])],
    );
    assert!(weak
        .mesh(
            TimelineTime::new(1, 48).unwrap(),
            RollingSettings::default()
        )
        .unwrap()
        .is_none());
    assert!(weak.mesh(time(1), RollingSettings::default()).unwrap().is_some());
}

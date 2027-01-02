use super::*;
use crate::{EffectFrameContext, EffectProjectGeometry};
use mondrian_core::{Rational, SampleAspectRatio, TimelineTimeRange};

const SIZE: [u32; 2] = [97, 71];
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

fn time(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).unwrap()
}
fn context(count: i64) -> EffectFrameContext {
    EffectFrameContext::new(
        Rational::FPS_25,
        EffectProjectGeometry::new(SIZE[0], SIZE[1], SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(time(0), time(count)).unwrap(),
    )
    .unwrap()
}
fn settings() -> Shutter {
    Shutter { control: 1, angle: 180., samples: 5, detail: 20 }
}
fn image(offset: i32) -> Vec<Pixel> {
    (0..SIZE[0] * SIZE[1])
        .map(|i| {
            let x = (i % SIZE[0]).wrapping_sub(offset as u32);
            let y = i / SIZE[0];
            let mut z = x.wrapping_mul(0x9e3779b9) ^ y.wrapping_mul(0x85ebca6b);
            z = (z ^ (z >> 16)).wrapping_mul(0x7feb352d);
            z = (z ^ (z >> 15)).wrapping_mul(0x846ca68b);
            let v = ((z ^ (z >> 16)) & 255) as f32 / 255.;
            [v, v, v, 1.]
        })
        .collect()
}

#[test]
fn maximum_shutter_uses_fifteen_distinct_phase_locked_frames() {
    for (control, current) in [(1, 7), (2, 14)] {
        let center = TimelineTime::new(37, 50).unwrap();
        let grade = MotionBlurGrade::new(
            Shutter { control, angle: 5000., samples: 256, detail: 100 },
            context(40),
            center,
            LUMA,
        )
        .unwrap()
        .unwrap();
        assert_eq!(grade.window().current(), current);
        let offsets = grade.window().shifts();
        assert_eq!(offsets.len(), 15);
        assert_eq!(offsets[current], TimelineTime::ZERO);
        assert!(offsets.windows(2).all(|v| v[1].checked_sub(v[0]).unwrap() == time(1)));
        assert_eq!(grade.segments().len(), 14);
        assert_eq!(
            grade.segments().iter().map(|s| s.phases().len()).sum::<usize>(),
            256
        );
        for segment in grade.segments() {
            assert_eq!(segment.from().abs_diff(segment.to()), 1);
            for &phase in segment.phases() {
                assert!(phase > 0. && phase <= 1.);
            }
        }
    }
}

#[test]
fn owner_boundaries_and_degenerate_exposures_have_no_fake_reads() {
    for shutter in [
        Shutter { angle: 0., ..settings() },
        Shutter { samples: 1, ..settings() },
    ] {
        assert!(MotionBlurGrade::new(shutter, context(25), time(10), LUMA).unwrap().is_none());
    }
    assert!(MotionBlurGrade::new(settings(), context(1), time(0), LUMA).unwrap().is_none());
    assert!(MotionBlurGrade::new(
        Shutter { control: 2, ..settings() },
        context(24),
        time(0),
        LUMA
    )
    .unwrap()
    .is_none());
    let start = MotionBlurGrade::new(settings(), context(24), time(0), LUMA).unwrap().unwrap();
    assert_eq!(start.window().shifts(), &[time(0), time(1)]);
    let end = MotionBlurGrade::new(
        settings(),
        context(24),
        TimelineTime::new(47, 50).unwrap(),
        LUMA,
    )
    .unwrap()
    .unwrap();
    assert_eq!(end.window().shifts(), &[time(-1), time(0)]);
    let edge = MotionBlurGrade::new(
        Shutter { angle: 5000., samples: 256, ..settings() },
        context(2),
        time(0),
        LUMA,
    )
    .unwrap()
    .unwrap();
    assert_eq!(edge.window().shifts().len(), 2);
    assert!(edge.segments()[0].phases().iter().filter(|&&x| x == 1.).count() > 100);
    for bad in [
        Shutter { control: 3, ..settings() },
        Shutter { detail: 4, ..settings() },
        Shutter { samples: 257, ..settings() },
        Shutter { angle: f32::NAN, ..settings() },
    ] {
        assert!(MotionBlurGrade::new(bad, context(24), time(1), LUMA).is_err());
    }
    assert!(MotionBlurGrade::new(settings(), context(24), time(24), LUMA).is_err());
}

#[test]
fn changing_velocity_uses_each_side_and_reconstructs_known_shutter_taps() {
    let grade = MotionBlurGrade::new(settings(), context(3), time(1), LUMA).unwrap().unwrap();
    let a = image(-5);
    let b = image(0);
    let c = image(10);
    let frames = [a.as_slice(), b.as_slice(), c.as_slice()];
    let bytes = grade.scratch_bytes(SIZE).unwrap();
    let out = motion_blur_frame_f32(&grade, SIZE, &frames, bytes, || Ok::<_, ()>(())).unwrap();
    let mut exact = 0;
    for y in 20..50 {
        for x in 25..70 {
            let i = y * SIZE[0] as usize + x;
            let expected = (b[i + 1][0] * 1.5 + b[i][0] * 1.5 + b[i - 1][0] + b[i - 2][0]) / 5.;
            exact += usize::from((out[i][0] - expected).abs() < 1e-5);
        }
    }
    assert!(exact > 1300, "{exact} exact phased samples");
    assert!(matches!(
        motion_blur_frame_f32(&grade, SIZE, &frames, bytes - 1, || Ok::<_, ()>(())),
        Err(IntegrationError::Analysis(FlowError::Budget { .. }))
    ));
    assert!(matches!(
        motion_blur_frame_f32(&grade, SIZE, &frames[..2], bytes, || Ok::<_, ()>(())),
        Err(IntegrationError::InvalidWindow)
    ));
    let mut count = 0;
    let result = motion_blur_frame_f32(&grade, SIZE, &frames, bytes, || {
        count += 1;
        if count > 200 {
            Err("stop")
        } else {
            Ok(())
        }
    });
    assert!(matches!(result, Err(IntegrationError::Checkpoint("stop"))));
}

#[test]
fn a_cut_blocks_all_farther_intervals_including_sparse_exposures() {
    let grade = MotionBlurGrade::new(
        Shutter { control: 2, angle: 1400., samples: 2, ..settings() },
        context(4),
        time(3),
        LUMA,
    )
    .unwrap()
    .unwrap();
    assert!(grade.segments().iter().any(|segment| segment.phases().is_empty()));
    let current = image(0);
    let old = image(-8);
    let blank = vec![[90., -1., 4., 0.]; current.len()];
    let frames = [
        old.as_slice(),
        old.as_slice(),
        blank.as_slice(),
        current.as_slice(),
    ];
    let out = motion_blur_frame_f32(&grade, SIZE, &frames, u64::MAX, || Ok::<_, ()>(())).unwrap();
    assert_eq!(out, current);
}

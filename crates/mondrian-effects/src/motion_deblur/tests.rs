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

fn controls() -> Deblur {
    Deblur {
        duration: 1,
        method: Method::Standard,
        strength: 100.,
        sensitivity: 50.,
    }
}
fn grade(settings: Deblur) -> MotionDeblurGrade {
    MotionDeblurGrade::new(settings, context(20), time(7), LUMA).unwrap().unwrap()
}
fn defocused(sharp: &[Pixel]) -> Vec<Pixel> {
    let mut out = sharp.to_vec();
    for (i, w) in sharp.windows(3).enumerate() {
        out[i + 1] = std::array::from_fn(|c| w[1][c] * 0.5 + (w[0][c] + w[2][c]) * 0.25);
    }
    out
}
fn error(input: &[Pixel], reference: &[Pixel]) -> f64 {
    input.iter().zip(reference).map(|(a, b)| f64::from(a[0] - b[0]).powi(2)).sum()
}
fn render(grade: &MotionDeblurGrade, frames: &[&[Pixel]]) -> Vec<Pixel> {
    motion_deblur_frame_f32(grade, SIZE, frames, u64::MAX, || Ok::<_, ()>(())).unwrap()
}

#[test]
fn motion_deblur_recovers_a_sharp_translating_prior_under_acceleration() {
    let sharp = image(0);
    let blurred = defocused(&sharp);
    let before = image(-2);
    let after = image(3);
    let mut methods = Vec::new();
    for method in [Method::Standard, Method::HighQuality] {
        let g = grade(Deblur { method, ..controls() });
        let output = render(&g, &[&before, &blurred, &after]);
        let baseline = error(&blurred, &sharp);
        let recovered = error(&output, &sharp);
        assert!(
            recovered < baseline * 0.9,
            "{method:?} {recovered} vs {baseline}"
        );
        assert!(output.iter().all(|v| v[3] == 1.));
        methods.push(output);
    }
    assert_ne!(methods[0], methods[1]);
}
#[test]
fn motion_deblur_cut_blocks_distant_frames_and_static_images_are_unchanged() {
    let prior = image(0);
    let input = defocused(&prior);
    let cut = vec![[0., 0., 0., 0.]; input.len()];
    let g = grade(Deblur { duration: 3, ..controls() });
    assert_eq!(
        render(&g, &[&prior, &prior, &cut, &input, &cut, &prior, &prior]),
        input
    );
    assert_eq!(render(&g, &[input.as_slice(); 7]), input);
    assert_ne!(
        render(&g, &[&prior, &prior, &cut, &input, &prior, &prior, &prior]),
        input
    );
}
#[test]
fn motion_deblur_preserves_signed_hdr_and_coverage_without_hidden_rgb() {
    let mut prior = image(0);
    for v in &mut prior {
        *v = [v[0] * 2. - 0.4, v[0] * 1.15, v[0] - 0.2, 0.625];
    }
    let mut input = defocused(&prior);
    for p in [&mut prior, &mut input] {
        for i in (0..p.len()).step_by(67) {
            p[i] = [12., -4., 0., 0.001];
        }
    }
    let out = render(&grade(controls()), &[&prior, &input, &prior]);
    assert!(error(&out, &prior) < error(&input, &prior));
    assert!(out.iter().any(|v| v[0] > 1. && v[3] > 0.5));
    assert!(out.iter().any(|v| v[0] < 0.));
    for (a, b) in out.iter().zip(input.iter()) {
        assert_eq!(a[3], b[3]);
        if b[3] < 0.02 {
            assert_eq!(a, b);
        }
    }
}
#[test]
fn motion_deblur_bounds_budget_and_cancellation_are_checked_before_publication() {
    let g = grade(controls());
    let prior = image(0);
    let frames = [prior.as_slice(); 3];
    let min = g.scratch_bytes(SIZE).unwrap();
    assert!(
        matches!(motion_deblur_frame_f32(&g,SIZE,&frames,min-1,||Ok::<_,()>(())),Err(IntegrationError::Analysis(FlowError::Budget{required,..}))if required==min)
    );
    let mut checks = 0;
    assert!(matches!(
        motion_deblur_frame_f32(&g, SIZE, &frames, min, || {
            checks += 1;
            if checks == 25 {
                Err(9)
            } else {
                Ok(())
            }
        }),
        Err(IntegrationError::Checkpoint(9))
    ));
    assert!(matches!(
        motion_deblur_frame_f32(&g, SIZE, &frames[..2], min, || Ok::<_, ()>(())),
        Err(IntegrationError::InvalidWindow)
    ));
    for settings in [
        Deblur { strength: 0., ..controls() },
        Deblur { sensitivity: 0., ..controls() },
    ] {
        assert!(MotionDeblurGrade::new(settings, context(20), time(7), LUMA).unwrap().is_none());
    }
    for settings in [
        Deblur { strength: 201., ..controls() },
        Deblur { sensitivity: f32::NAN, ..controls() },
        Deblur { duration: 4, ..controls() },
    ] {
        assert!(MotionDeblurGrade::new(settings, context(20), time(7), LUMA).is_err());
    }
}

#[test]
fn motion_deblur_high_quality_recovers_oblique_and_wider_trails() {
    let prior = image(0);
    for offset in [SIZE[0] as usize + 1, 2] {
        let mut blurred = prior.clone();
        for i in offset..prior.len() - offset {
            blurred[i] = std::array::from_fn(|k| {
                prior[i][k] * 0.5 + (prior[i - offset][k] + prior[i + offset][k]) * 0.25
            });
        }
        let frames = [prior.as_slice(), blurred.as_slice(), prior.as_slice()];
        let basic = render(&grade(controls()), &frames);
        let full = render(
            &grade(Deblur { method: Method::HighQuality, ..controls() }),
            &frames,
        );
        assert!(error(&full, &prior) < error(&basic, &prior) * 0.95);
        assert!(error(&full, &prior) < error(&blurred, &prior) * 0.90);
    }
}
#[test]
fn motion_deblur_strength_scales_the_fit_and_sensitivity_controls_admission() {
    let prior = image(0);
    let blurred = defocused(&prior);
    let run = |strength, sensitivity| {
        render(
            &grade(Deblur { strength, sensitivity, ..controls() }),
            &[&prior, &blurred, &prior],
        )
    };
    let full = run(100., 50.);
    let half = run(50., 50.);
    let limited = run(200., 50.);
    for i in 0..prior.len() {
        let diff = full[i][0] - blurred[i][0];
        assert!((half[i][0] - blurred[i][0] - 0.5 * diff).abs() < 1e-6);
        assert!((limited[i][0] - blurred[i][0] - 1.2 * diff).abs() < 1e-6);
    }
    let supported =
        |sensitivity| run(100., sensitivity).iter().zip(&blurred).filter(|(a, b)| a != b).count();
    assert!(supported(100.) > supported(1.));
}

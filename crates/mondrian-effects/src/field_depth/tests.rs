use super::*;
use crate::{
    AuxiliaryPolicy, AuxiliaryResolution, EffectColorDomain, EffectFloatFrameView,
    EffectValueFormat, EffectWorkingPrecision,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling};

fn depth_plane(w: u32, h: u32, z: &[[f32; 4]]) -> AuxiliaryFloatFrame<'_> {
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    AuxiliaryFloatFrame::new(
        EffectFloatFrameView::new(
            EffectFrameExtent::new(w, h),
            format,
            ImageSampling::UNIT_SQUARE,
            z,
        ),
        AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
    )
}
fn grade(radius: f32) -> FieldDepthGrade {
    FieldDepthGrade::new(5., radius, 0., 50.).unwrap()
}

#[test]
fn field_depth_uses_real_distance_and_bias_changes_rate_without_displacing_focus() {
    let layout = |bias| {
        FieldDepthGrade::new(100., 1000., 20., bias)
            .unwrap()
            .plan(EffectFrameExtent::new(1, 1))
            .unwrap()
    };
    let mid = layout(50.);
    for z in [90., 95., 100., 110.] {
        assert_eq!(mid.radius(z), 0.);
    }
    assert_eq!(mid.radius(160.), 500.);
    assert_eq!(mid.radius(40.), -500.);
    assert!(layout(0.).radius(125.) < mid.radius(125.));
    assert!(layout(100.).radius(125.) > mid.radius(125.));
    let far = FieldDepthGrade::new(-f32::MAX, 1000., 0., 50.)
        .unwrap()
        .plan(EffectFrameExtent::new(1, 1))
        .unwrap();
    assert_eq!(far.radius(f32::MAX), 1000.);
    for bad in [
        (f32::NAN, 0., 0., 0.),
        (1., 1001., 50., 0.),
        (1., 2., 10001., 0.),
        (1., 1., 1., 101.),
    ] {
        assert_eq!(
            FieldDepthGrade::new(bad.0, bad.1, bad.2, bad.3),
            Err(FieldDepthError::Range)
        );
    }
}

#[test]
fn field_depth_separates_focused_occluders_and_spreads_only_the_near_silhouette() {
    let red = [2., 0., 0., 1.];
    let blue = [0., 0., 1., 1.];
    for radius in [2., 8., 31.75] {
        let mut original = [blue; 17];
        original[..8].fill(red);
        let mut data = [[12., 0., 0., 1.]; 17];
        data[..8].fill([5., 0., 0., 1.]);
        let mut sharp = original;
        field_depth_frame_f32(&mut sharp, 17, 1, depth_plane(17, 1, &data), grade(radius)).unwrap();
        assert_eq!(&sharp[..8], &original[..8]);
        for p in &sharp[8..] {
            assert_eq!(p[0], 0.);
            assert!((p[2] - 1.).abs() < 1e-5);
        }
        data[..8].fill([0., 0., 0., 1.]);
        data[8..].fill([5., 0., 0., 1.]);
        let mut near = original;
        field_depth_frame_f32(&mut near, 17, 1, depth_plane(17, 1, &data), grade(radius)).unwrap();
        for p in &near[7..9] {
            assert!(p[0] > 0. && p[2] > 0., "{radius}: {p:?}");
            assert!((p[0] * 0.5 + p[2] - 1.).abs() < 1e-5);
            assert!((p[3] - 1.).abs() < 1e-5);
        }
    }
}

#[test]
fn field_depth_flat_coverage_is_preserved_on_odd_and_degenerate_axes() {
    for (w, h) in [(1, 1), (1, 97), (67, 1), (21, 19)] {
        let original = [-0.4, 1.25, 0.7, 0.00001];
        let mut primary = vec![original; (w * h) as usize];
        for z in [0., 1.25, 5., 17.] {
            primary.fill(original);
            field_depth_frame_f32(
                &mut primary,
                w,
                h,
                depth_plane(1, 1, &[[z, 0., 0., 1.]]),
                grade(1000.),
            )
            .unwrap();
            assert!(primary
                .iter()
                .all(|p| p.iter().zip(original).all(|(x, y)| (x - y).abs() < 2e-6)));
        }
    }
}

#[test]
fn field_depth_transparent_emission_never_enters_apertures_and_invalid_depth_is_preserved() {
    let mut source = [[0.1, 0.25, 0.75, 1.]; 19];
    source[7] = [50_000., -87., 9000., 0.];
    source[15] = [30., 0., 0., 1.];
    let mut depth = [[19., 0., 0., 1.]; 19];
    depth[15] = [0.; 4];
    let mut output = source;
    field_depth_frame_f32(&mut output, 19, 1, depth_plane(19, 1, &depth), grade(5.5)).unwrap();
    assert_eq!(output[15], source[15]);
    assert!(output[7][3] > 0.);
    for (i, p) in output.iter().enumerate() {
        if i != 15 {
            assert!(p[..3].iter().zip(source[0]).all(|(x, y)| (x - y).abs() < 2e-6));
        }
    }
    let mut off = source;
    field_depth_frame_f32(&mut off, 19, 1, depth_plane(19, 1, &depth), grade(0.)).unwrap();
    assert_eq!(off, source);
}

#[test]
fn field_depth_bounds_workspace_and_propagates_cancel_before_writing() {
    let g = grade(1000.);
    let extent = EffectFrameExtent::new(4096, 2160);
    assert_eq!(g.scratch_bytes(extent), 188_749_312);
    assert_eq!(g.plan(extent).unwrap().level_count(), 9);
    assert_eq!(grade(2.).scratch_bytes(extent), 0);
    assert!(matches!(
        g.plan(EffectFrameExtent::new(8192, 8192)),
        Err(FieldDepthError::Budget)
    ));
    assert!(matches!(
        g.plan(EffectFrameExtent::new(u32::MAX, 1)),
        Err(FieldDepthError::Grid)
    ));
    let original = [[0.1, 0.2, 0.3, 0.4]; 35];
    let mut primary = original;
    let mut cancel = 0;
    let result = apply_field_depth_controlled(
        &mut primary,
        7,
        5,
        depth_plane(1, 1, &[[2., 0., 0., 1.]]),
        g,
        &mut || {
            cancel += 1;
            if cancel >= 5 {
                Err(())
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(result, Err(()));
    assert_eq!(primary, original);
}

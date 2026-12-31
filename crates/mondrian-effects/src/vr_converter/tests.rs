use super::*;
use crate::{EffectColorDomain, EffectFloatFrame, EffectValueFormat, EffectWorkingPrecision};
use mondrian_core::{ColorFrameAlpha, ImageSampling};

fn grade(
    source: VrProjection,
    target: VrProjection,
    layout: VrFrameLayout,
    width: u32,
) -> VrConverterGrade {
    VrConverterGrade::new(source, target, layout, width, 180., [0.; 3], false).unwrap()
}

fn frame(w: u32, h: u32, mut color: impl FnMut(u32, u32) -> [f32; 4]) -> EffectFloatFrame {
    EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(w, h),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        (0..w * h).map(|p| color(p % w, p / w)).collect(),
    )
    .unwrap()
}

#[test]
fn converter_preserves_every_odd_eye_pixel_and_admits_only_complete_faces() {
    let packed = grade(
        VrProjection::Cube,
        VrProjection::Equirectangular,
        VrFrameLayout::SideBySide,
        257,
    );
    assert_eq!(packed.output_extent(), EffectFrameExtent::new(257, 64));
    assert!(!packed.accepts_input(EffectFrameExtent::new(5, 2)));
    assert!(packed.accepts_input(EffectFrameExtent::new(6, 2)));
    assert!(vr_converter_frame_f32(frame(5, 2, |_, _| [1.; 4]), packed).is_err());
    for mode in VrFrameLayout::ALL {
        for source in VrProjection::ALL {
            for target in VrProjection::ALL {
                let grade = VrConverterGrade::new(
                    source,
                    target,
                    mode,
                    257,
                    270.,
                    [13., 57., -171.],
                    false,
                )
                .unwrap();
                let eye = |x: u32, y: u32, w: u32, h: u32| match mode {
                    VrFrameLayout::Monoscopic => 0,
                    VrFrameLayout::OverUnder => usize::from(y >= h / 2),
                    VrFrameLayout::SideBySide => usize::from(x >= w / 2),
                };
                let colors = [[2., 0., -1., 0.5], [0., 3., -1., 1.]];
                let image = frame(55, 31, |x, y| colors[eye(x, y, 55, 31)]);
                let result = vr_converter_frame_f32(image, grade).unwrap();
                assert_eq!(result.extent(), grade.output_extent());
                let h = result.extent().height();
                let mut count = [0; 2];
                for (i, p) in result.pixels().iter().enumerate() {
                    let idx = eye(i as u32 % 257, i as u32 / 257, 257, h);
                    assert!(p.iter().all(|v| v.is_finite()));
                    assert_eq!(
                        p[1 - idx],
                        0.,
                        "eye leak at {i} ({mode:?} {source:?} {target:?})"
                    );
                    if p[3] > 0. {
                        count[idx] += 1;
                        assert!((p[idx] - colors[idx][idx]).abs() < 1e-5);
                    }
                }
                assert!(count[0] > 100 && (mode == VrFrameLayout::Monoscopic || count[1] > 100));
            }
        }
    }
}

#[test]
fn converter_does_not_interpolate_with_the_next_atlas_cell() {
    let eye = Rect { origin: [7, 3], size: [18, 12] };
    let face = eye.face(4);
    for (pt, expected) in [([12, 12], 1), ([19, 12], 0), ([15, 8], 2), ([15, 15], 3)] {
        let tap = eye.cube_tap(4, face, pt, false);
        assert!(eye.face(expected).contains(tap), "{pt:?} => {tap:?}");
    }
    for face in 0..6 {
        let tile = eye.face(face);
        for n in 0..6 {
            let at = [tile.origin[0] as i32 + n, tile.origin[1] as i32 + 3];
            let (actual, st) = grid::face_plane(eye.cube_ray(at));
            assert_eq!(actual, face);
            assert_eq!(tile.texel(st).map(|v| v.round() as i32), [n, 3]);
        }
    }
}

#[test]
fn converter_integrates_across_the_meridian_in_associated_color() {
    let grade = VrConverterGrade::new(
        VrProjection::Equirectangular,
        VrProjection::Fisheye,
        VrFrameLayout::Monoscopic,
        257,
        180.,
        [0., 180., 0.],
        false,
    )
    .unwrap();
    let output = vr_converter_frame_f32(
        frame(8, 3, |x, _| match x {
            0 => [-6., 4., 1., 1.],
            7 => [1e7, 1e7, 1e7, 0.],
            _ => [1., 1., 1., 1.],
        }),
        grade,
    )
    .unwrap();
    assert_eq!(output.pixels()[0], [0.; 4]);
    assert_eq!(output.pixels()[128 * 257 + 128], [-6., 4., 1., 0.5]);
}

#[test]
fn converter_rejects_invalid_controls_and_never_truncates_the_output() {
    let make = |width, fov, tilt| {
        VrConverterGrade::new(
            VrProjection::Cube,
            VrProjection::Fisheye,
            VrFrameLayout::OverUnder,
            width,
            fov,
            [tilt, 0., 0.],
            true,
        )
    };
    assert_eq!(
        make(16384, 180., 0.).unwrap().output_extent(),
        EffectFrameExtent::new(16384, 32768)
    );
    for (w, fov, tilt) in [
        (255, 180., 0.),
        (16385, 180., 0.),
        (256, 0., 0.),
        (256, 361., 0.),
        (256, f32::NAN, 0.),
        (256, 360., f32::INFINITY),
    ] {
        assert!(make(w, fov, tilt).is_err());
    }
}

#[test]
fn converter_respects_yaw_and_inverse_at_the_lens_axis() {
    for (inverse, expected) in [(false, 0), (true, 1)] {
        let grade = VrConverterGrade::new(
            VrProjection::Cube,
            VrProjection::Fisheye,
            VrFrameLayout::Monoscopic,
            257,
            180.,
            [0., 90., 0.],
            inverse,
        )
        .unwrap();
        let eye = Rect { origin: [0, 0], size: [257; 2] };
        let axis = grade.direction(eye, [128, 128]).unwrap();
        assert_eq!(grid::face_plane(axis), (expected, [0., 0.]));
    }
}

use super::*;
use crate::{
    AuxiliaryPolicy, AuxiliaryResolution, EffectColorDomain, EffectFrameExtent, EffectValueFormat,
    EffectWorkingPrecision,
};
use mondrian_core::ColorFrameAlpha;

fn view(pixels: &[[f32; 4]], width: u32) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(width, pixels.len() as u32 / width),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    )
}

fn auxiliary(pixels: &[[f32; 4]], width: u32) -> AuxiliaryFloatFrame<'_> {
    AuxiliaryFloatFrame::new(
        view(pixels, width),
        AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
    )
}

#[test]
fn shatter_all_partitions_tile_the_odd_aperture_exactly() {
    for p in Pattern::ALL {
        for (n, angle, origin) in [
            (1, 0., [128.; 2]),
            (13, 31., [88., 183.]),
            (38, 77., [3., 147.]),
        ] {
            let tiles = Partition::new(p, n, angle, origin).unwrap();
            let mut coverage = 0f64;
            for t in tiles.cells.iter() {
                let size = t[0][2] as usize;
                assert!((3..=8).contains(&size));
                for i in 0..size {
                    let a = solids::vertex(t, i).as_dvec2();
                    let b = solids::vertex(t, (i + 1) % size).as_dvec2();
                    coverage += a.perp_dot(b) * 0.5;
                }
            }
            assert!((coverage - 1.).abs() < 1e-5, "{p:?} {n} area={coverage}");
        }
    }
}

#[test]
fn shatter_real_connected_custom_map_keeps_white_and_separates_islands() {
    let custom = Partition::new(Pattern::Custom, 2, 0., [128.; 2]).unwrap();
    let p = ShatterSettings {
        fixed_white: true,
        render: RenderMode::Fixed,
        ..Default::default()
    };
    let mut hit = Impact { age: 0.3, ..Default::default() };
    hit.forces[0].radius = 5.;
    let grade = ShatterGrade::new(custom, p, &[hit]).unwrap();
    let labels = [[0., 0., 0., 1.], [1.; 4], [1.; 4], [0., 0., 0., 1.]];
    let raw = [[-0.2, 0.7, 4., 0.6]; 16 * 8];
    let src = view(&raw, 16);
    assert!(shatter_frame_f32(src, &[None; 5], &grade).is_err());
    let map = auxiliary(&labels, 2);
    let c = grade
        .controls(
            src.extent(),
            src.sampling(),
            [Some(map.transform), None, None, None, None],
        )
        .unwrap();
    let groups =
        solids::components::<EffectFloatFrameError>(&c, &grade, Some(map), &mut || Ok(())).unwrap();
    let left = solids::body(&c, &grade, 2, &groups, None).unwrap().pivot;
    let right = solids::body(&c, &grade, 12, &groups, None).unwrap().pivot;
    assert!((left - Vec2::new(0.75, 0.25)).length() < 1e-5);
    assert!((right - Vec2::new(0.25, 0.75)).length() < 1e-5);
    let output = shatter_frame_f32(src, &[Some(map), None, None, None, None], &grade).unwrap();
    for (i, pixel) in output.iter().enumerate() {
        let white = (i % 16 >= 8) != (i / 16 >= 4);
        if white {
            assert!((pixel[3] - 0.6).abs() < 1e-5, "{i} {pixel:?}");
        } else {
            assert_eq!(*pixel, [0.; 4]);
        }
    }
}

#[test]
fn shatter_first_impact_freezes_velocity_and_current_gradient_selects_it() {
    let cells = Partition::new(Pattern::Bricks, 6, 0., [128.; 2]).unwrap();
    let p = ShatterSettings { render: RenderMode::Detached, ..Default::default() };
    let mut first = Impact { age: 0.08, threshold: 50., ..Default::default() };
    first.forces[0].radius = 5.;
    let mut second = Impact { age: 0.06, ..first };
    second.forces[0].strength = -7.;
    let first_only = ShatterGrade::new(cells.clone(), p, &[first]).unwrap();
    let both = ShatterGrade::new(cells.clone(), p, &[first, second]).unwrap();
    let raw = [[1.; 4]; 32 * 18];
    let source = view(&raw, 32);
    let expected = shatter_frame_f32(source, &[None; 5], &first_only).unwrap();
    assert!(expected.iter().any(|p| p[3] > 0.));
    assert_eq!(
        shatter_frame_f32(source, &[None; 5], &both).unwrap(),
        expected
    );
    assert!(shatter_frame_f32(
        source,
        &[None, Some(auxiliary(&raw, 32)), None, None, None],
        &both
    )
    .unwrap()
    .iter()
    .all(|p| p[3] == 0.));
    assert!(ShatterGrade::new(cells, p, &[second, first]).is_err());
}

#[test]
fn shatter_forces_obey_phase_and_reject_impossible_work() {
    assert!(Partition::new(Pattern::Custom, 201, 0., [128.; 2]).is_err());
    let grid = Partition::new(Pattern::Squares, 200, 0., [128.; 2]).unwrap();
    assert!(matches!(
        ShatterGrade::new(grid, Default::default(), &vec![Impact::default(); 2000]),
        Err(ShatterError::Budget)
    ));
    let mut p = ShatterSettings {
        surfaces: [Surface::Layer, Surface::Solid, Surface::Original],
        ..Default::default()
    };
    p.lighting.kind = crate::card_dance::CardLight::Unlit;
    let tiles = Partition::new(Pattern::Bricks, 4, 0., [128.; 2]).unwrap();
    let raw = [[1.; 4]; 16 * 9];
    let layer = [[0., -0.5, 1.25, 0.7]];
    for camera in [
        CardProjection::Orthographic,
        CardProjection::Perspective,
        CardProjection::CornerPin,
    ] {
        p.camera.projection = camera;
        let grade = ShatterGrade::new(tiles.clone(), p, &[Impact::default()]).unwrap();
        let out = shatter_frame_f32(
            view(&raw, 16),
            &[None, None, Some(auxiliary(&layer, 1)), None, None],
            &grade,
        )
        .unwrap();
        for v in &out {
            assert!(
                (v[1] + 0.5).abs() < 1e-5 && (v[3] - 0.7).abs() < 1e-5,
                "{v:?}"
            );
        }
    }
}

#[test]
fn shatter_long_impulse_search_can_cancel_before_rasterization() {
    let grid = Partition::new(Pattern::Squares, 3, 0., [128.; 2]).unwrap();
    let grade = ShatterGrade::new(
        grid,
        Default::default(),
        &vec![Impact { age: 0.4, ..Default::default() }; 8192],
    )
    .unwrap();
    let mut checks = 0;
    let src = [[1.; 4]; 64];
    let output = apply_controlled(view(&src, 8), &[None; 5], &grade, &mut || {
        checks += 1;
        if checks == 5 {
            return Err(crate::EffectFloatExecutionError::Shatter(
                ShatterError::Sources,
            ));
        }
        Ok(())
    });
    assert!(matches!(
        output,
        Err(crate::EffectFloatExecutionError::Shatter(
            ShatterError::Sources
        ))
    ));
    assert_eq!(checks, 5);
}

#[test]
fn shatter_resting_walls_are_hidden_only_when_backed_by_solid_neighbors() {
    let mut settings = ShatterSettings {
        extrusion: 2.,
        tint: [0., 0., 1., 1.],
        ..Default::default()
    };
    settings.lighting.kind = crate::card_dance::CardLight::Unlit;
    let sheet = [[1., 0., 0., 0.5]; 64 * 32];
    let mut impact = Impact { age: 0.125, threshold: 25., ..Default::default() };
    impact.forces[0].radius = 5.;
    let mut map = [[1.; 4]; 8];
    let render = |settings, field: &[[f32; 4]]| {
        let tiles = Partition::new(Pattern::Squares, 8, 0., [128.; 2]).unwrap();
        let grade = ShatterGrade::new(tiles, settings, &[impact]).unwrap();
        shatter_frame_f32(
            view(&sheet, 64),
            &[None, Some(auxiliary(field, 8)), None, None, None],
            &grade,
        )
        .unwrap()
    };
    let untouched = render(settings, &map);
    for (i, p) in untouched.iter().enumerate() {
        assert_eq!(*p, sheet[i], "pixel {i}");
    }
    map[6] = [0., 0., 0., 1.];
    settings.render = RenderMode::Fixed;
    let hole = render(settings, &map);
    // These rays cross x=.625 on a contiguous surface. Only the second
    // traverses the opening [.75,.875] and sees the exposed blue wall.
    assert_eq!(hole[16 * 64 + 37], sheet[0]);
    assert_eq!(hole[16 * 64 + 45], [0.5, 0., 0.5, 1.]);
}

#[test]
fn shatter_crossing_camera_retains_only_frustum_candidates() {
    use mondrian_core::{Rational, SampleAspectRatio};
    let settings = ShatterSettings {
        viscosity: 0.,
        rotation_speed: 0.,
        jitter: 0.,
        mass_variance: 0.,
        gravity: 100.,
        inclination: -90.,
        ..Default::default()
    };
    let mut impact = Impact { age: 0.205, ..Default::default() };
    impact.forces[0].strength = 1e-5;
    impact.forces[0].radius = 5.;
    let tiles = Partition::new(Pattern::Squares, 32, 0., [128.; 2]).unwrap();
    let grade = ShatterGrade::new(tiles, settings, &[impact]).unwrap();
    for sampling in [
        ImageSampling::UNIT_SQUARE,
        ImageSampling::new(
            SampleAspectRatio::new(4, 3).unwrap(),
            [Rational::new(1, 2), Rational::new(1, 3)],
        )
        .unwrap(),
    ] {
        // z_front = 2 - 50 * .205², z_back = z_front + .2.
        // Only a narrow cone near the optical axis overlaps the screen.
        let c = grade.controls(EffectFrameExtent::new(128, 72), sampling, [None; 5]).unwrap();
        let mut candidates = 0;
        for (i, cell) in grade.tiles().iter().enumerate() {
            let body = solids::body(&c, &grade, i, &[], None).unwrap();
            let bounds = body.bounds(&c, cell);
            if bounds.is_some() {
                candidates += 1;
                assert_eq!(bounds, Some([0, 0, 127, 71]));
            }
            let pivot = body.pivot - Vec2::splat(0.5);
            if pivot.abs().max_element() < 0.02 {
                assert!(bounds.is_some());
            }
        }
        assert_eq!(candidates, 4);
    }
}

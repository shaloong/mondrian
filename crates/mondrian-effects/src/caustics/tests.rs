use super::*;
use crate::{
    AuxiliaryPolicy, AuxiliaryResolution, EffectColorDomain, EffectValueFormat,
    EffectWorkingPrecision,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling};
use std::hash::DefaultHasher;

fn frame(width: u32, height: u32, pixels: &[[f32; 4]]) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(width, height),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    )
}

fn source(width: u32, height: u32, pixels: &[[f32; 4]]) -> AuxiliaryFloatFrame<'_> {
    AuxiliaryFloatFrame::new(
        frame(width, height, pixels),
        AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
    )
}

fn clear_material() -> CausticsParameters {
    CausticsParameters {
        ambient: 1.,
        diffuse: 0.,
        specular: 0.,
        surface_opacity: 0.,
        ..Default::default()
    }
}

#[test]
fn caustics_grade_validates_limits_and_canonicalizes_identity() {
    let hash = |p| {
        let mut state = DefaultHasher::new();
        CausticsGrade::new(p).unwrap().hash_state(&mut state);
        state.finish()
    };
    let p = CausticsParameters::default();
    assert_eq!(hash(p), hash(CausticsParameters { blur: -0., ..p }));
    assert_ne!(
        hash(p),
        hash(CausticsParameters { sky_repeat: Repeat::Tile, ..p })
    );
    assert_ne!(
        hash(p),
        hash(CausticsParameters { light_type: Light::Point, ..p })
    );
    assert_ne!(hash(p), hash(CausticsParameters { wave_height: 0., ..p }));
    for invalid in [
        CausticsParameters { smoothing: 50.001, ..p },
        CausticsParameters { light_height: 0., ..p },
        CausticsParameters { refractive_index: 0.8, ..p },
        CausticsParameters { surface_color: [f32::INFINITY; 4], ..p },
        CausticsParameters { sky_scale: f32::NAN, ..p },
    ] {
        assert!(matches!(
            CausticsGrade::new(invalid),
            Err(CausticsError::Parameter(_))
        ));
    }
    let grade = CausticsGrade::new(p).unwrap();
    assert_eq!(
        grade.scratch_bytes(EffectFrameExtent::new(4096, 2160)),
        Some(70_778_880)
    );
    assert_eq!(
        grade.scratch_bytes(EffectFrameExtent::new(8192, 4097)),
        None
    );
    let max_grid = grade
        .controls(
            EffectFrameExtent::new(8192, 4096),
            ImageSampling::UNIT_SQUARE,
            [None; 3],
        )
        .unwrap();
    assert!(u64::from(max_grid.sampling[3] as u32) * (1 << 25) <= u64::from(u32::MAX));
}

#[test]
fn caustics_signed_projection_wrap_and_masked_hdr_samples() {
    let backdrop = [[0.; 4]; 6];
    let primary = frame(6, 1, &backdrop);
    let red = [1.5, -0.5, 0.25, 1.];
    let green = [0., 1., 0., 0.25];
    let image = [red, green];
    let compute = |repeat, scale| {
        let grade = CausticsGrade::new(CausticsParameters {
            bottom_repeat: repeat,
            bottom_scale: scale,
            ..clear_material()
        })
        .unwrap();
        caustics_frame_f32(primary, &[Some(source(2, 1, &image)), None, None], &grade).unwrap()
    };
    let zero = [0.; 4];
    assert_eq!(
        compute(Repeat::Once, 1.),
        [zero, zero, red, green, zero, zero]
    );
    assert_eq!(
        compute(Repeat::Tile, 1.),
        [red, green, red, green, red, green]
    );
    assert_eq!(
        compute(Repeat::Mirror, 1.),
        [green, red, red, green, green, red]
    );
    assert_eq!(
        compute(Repeat::Tile, -1.),
        [green, red, green, red, green, red]
    );
    let hidden = [red, [500., 80., -3., 0.]];
    let grade =
        CausticsGrade::new(CausticsParameters { bottom_scale: 0., ..clear_material() }).unwrap();
    let actual =
        caustics_frame_f32(primary, &[Some(source(2, 1, &hidden)), None, None], &grade).unwrap();
    assert_eq!(actual, [[1.5, -0.5, 0.25, 0.5]; 6]);
    assert!(caustics_frame_f32(primary, &[None; 2], &grade).is_err());
}

#[test]
fn caustics_separable_fractional_smoothing_matches_direct_convolution() {
    for n in [1, 3, 135] {
        let src: Vec<_> = (0..n).map(|i| ((i * 4047 + 31) % 65536) as u32).collect();
        let mut result = vec![0; n];
        for (r, f) in [(1, 0u32), (3, 171), (49, 255), (50, 0)] {
            raster::filter_line(&src, &mut result, 0, 1, n, r, f);
            for (x, actual) in result.iter().enumerate() {
                let mut total = 0;
                let mut count = 0;
                for dx in -r - 1..=r + 1 {
                    let weight = if dx.abs() <= r { 256 } else { f };
                    total += src[(x as i32 + dx).clamp(0, n as i32 - 1) as usize] * weight;
                    count += weight;
                }
                assert_eq!(*actual, (total + count / 2) / count);
            }
        }
    }
}

#[test]
fn caustics_four_tap_photon_mass_and_first_moments_are_exact() {
    for q in [64, 256] {
        for x in 0..=q {
            for y in 0..=q {
                let [a, b, c, d] = raster::weights(x, y, q);
                assert_eq!((a + b + c + d, b + d, c + d), (q, x, y));
            }
        }
    }
}

#[test]
fn caustics_active_surface_focuses_and_flat_limits_recover_primary() {
    const N: usize = 33;
    let floor = [[1.; 4]; N * N];
    let image = frame(N as u32, N as u32, &floor);
    let field: Vec<_> = (0..N * N)
        .map(|i| {
            let dx = i % N;
            let dy = i / N;
            let value = if (10..23).contains(&dx) && (10..23).contains(&dy) {
                1.
            } else {
                0.
            };
            [value, value, value, 1.]
        })
        .collect();
    let surface = source(N as u32, N as u32, &field);
    let compute = |p, water| {
        caustics_frame_f32(image, &[None, water, None], &CausticsGrade::new(p).unwrap()).unwrap()
    };
    let p = CausticsParameters {
        light_type: Light::Overhead,
        wave_height: 1.,
        smoothing: 1.5,
        water_depth: 0.8,
        caustics_strength: 1.,
        refractive_index: 1.5,
        ambient: 0.,
        diffuse: 1.,
        ..clear_material()
    };
    assert_eq!(compute(p, None), floor);
    assert_eq!(
        compute(CausticsParameters { wave_height: 0., ..p }, Some(surface)),
        floor
    );
    assert_eq!(compute(p, Some(source(1, 1, &[[1.; 4]]))), floor);
    let actual = compute(p, Some(surface));
    assert!(actual.iter().any(|px| px[0] > 1.1));
    assert!(actual.iter().any(|px| px[0] < 0.6));
    let unprojected = compute(
        CausticsParameters { refractive_index: 1., ..p },
        Some(surface),
    );
    assert!(unprojected.iter().all(|px| px[0] <= 1.));
    assert_eq!(
        unprojected,
        compute(CausticsParameters { water_depth: 0., ..p }, Some(surface))
    );
}

#[test]
fn caustics_cancellation_is_checked_between_filter_and_projection_rows() {
    #[derive(Debug, PartialEq)]
    enum Stop {
        Cancelled,
        Invalid,
    }
    impl From<CausticsError> for Stop {
        fn from(_: CausticsError) -> Self {
            Self::Invalid
        }
    }
    impl From<EffectFloatFrameError> for Stop {
        fn from(_: EffectFloatFrameError) -> Self {
            Self::Invalid
        }
    }
    let data = [[1.; 4]; 64];
    let grade =
        CausticsGrade::new(CausticsParameters { caustics_strength: 2., ..Default::default() })
            .unwrap();
    let mut calls = 0;
    let result = apply_caustics_controlled(
        frame(8, 8, &data),
        &[None, Some(source(8, 8, &data)), None],
        &grade,
        &mut || {
            calls += 1;
            if calls == 28 {
                Err(Stop::Cancelled)
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(result, Err(Stop::Cancelled));
    assert_eq!(calls, 28);
}

mod scene {
    use super::*;
    use crate::{EffectRasterBounds, SceneLighting, SceneProjection};
    use mondrian_core::{SceneLightFalloff as Falloff, SceneLightSample, SceneLightSource};
    use std::sync::Arc;

    fn freeze(samples: &[SceneLightSample]) -> CausticsGrade {
        let p = CausticsParameters {
            light_type: Light::FirstSequence,
            surface_opacity: 0.,
            specular: 0.,
            ambient: 0.25,
            diffuse: 1.,
            ..Default::default()
        };
        CausticsGrade::new(p)
            .unwrap()
            .with_scene_lighting(Arc::new(SceneLighting::freeze(samples).unwrap()))
    }
    fn render(grade: &CausticsGrade) -> [f32; 4] {
        caustics_frame_f32(frame(1, 1, &[[1.; 4]]), &[None; 3], grade).unwrap()[0]
    }
    fn point(position: [f32; 3], falloff: Falloff) -> SceneLightSample {
        SceneLightSample {
            source: SceneLightSource::Point { position, falloff },
            ..Default::default()
        }
    }
    fn geometry(transform: [f32; 6]) -> Option<SceneProjection> {
        Some(SceneProjection::from_layer(transform, ImageSampling::UNIT_SQUARE).unwrap())
    }
    fn hash(grade: &CausticsGrade) -> u64 {
        let mut state = DefaultHasher::new();
        grade.hash_state(&mut state);
        state.finish()
    }

    #[test]
    fn caustics_sequence_lighting_preserves_dark_first_light_and_ambient_order() {
        let red = SceneLightSample { color: [1., 0., 0.], ..Default::default() };
        let dark = SceneLightSample { intensity_percent: 0., ..Default::default() };
        let key = point([0.5, 0.5, 1.], Falloff::None);
        let pending = CausticsGrade::new(CausticsParameters {
            light_type: Light::FirstSequence,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            pending.validate_lighting(),
            Err(CausticsError::MissingSceneLights)
        );
        assert_eq!(render(&freeze(&[])), [0.25, 0.25, 0.25, 1.]);
        assert_eq!(render(&freeze(&[dark, key])), [0., 0., 0., 1.]);
        assert_eq!(render(&freeze(&[red, key])), [0.25, 0., 0., 1.]);
        assert_eq!(hash(&freeze(&[red])), hash(&freeze(&[red, key])));
        assert_ne!(hash(&freeze(&[red, key])), hash(&freeze(&[key, red])));
        let bound = freeze(&[key, red]);
        assert_eq!(
            bound.validate_lighting(),
            Err(CausticsError::MissingProjection)
        );
        let projected = bound.with_projection(geometry(crate::IDENTITY_AFFINE));
        assert_eq!(render(&projected), [1.25, 1.25, 1.25, 1.]);
        assert_ne!(hash(&projected), hash(&bound));
        assert_eq!(projected.with_projection(None), bound);
        assert_eq!(
            projected.with_scene_lighting(Arc::new(SceneLighting::freeze(&[key]).unwrap())),
            bound
        );
    }

    #[test]
    fn caustics_scene_positions_rebase_the_stage_and_obey_spatial_falloff() {
        let id = geometry(crate::IDENTITY_AFFINE);
        for (falloff, value) in [
            (Falloff::None, 1.25),
            (Falloff::Smooth { radius: 1., distance: 2. }, 0.75),
            (Falloff::InverseSquareClamped { radius: 1. }, 0.5),
        ] {
            let grade = freeze(&[point([0.5, 0.5, 2.], falloff)]).with_projection(id);
            assert_eq!(render(&grade), [value, value, value, 1.]);
        }
        let behind = freeze(&[point([0.5, 0.5, -2.], Falloff::None)]).with_projection(id);
        assert_eq!(render(&behind), [0.25, 0.25, 0.25, 1.]);
        let moved = freeze(&[point([2.5, 0.5, 1.], Falloff::None)]).with_projection(id);
        let centered = moved.with_projection(geometry([1., 0., 2., 0., 1., 0.]));
        assert!(render(&moved)[0] < render(&centered)[0]);
        let stage = EffectRasterBounds::centered_on(
            EffectFrameExtent::new(1, 1),
            EffectFrameExtent::new(5, 1),
        )
        .unwrap();
        assert_eq!(render(&centered.with_stage(stage)), render(&moved));
        let spot = SceneLightSample {
            source: SceneLightSource::Spot {
                position: [0.5, 0.5, 1.],
                target: [0.5, 0.5, 0.],
                cone_angle_degrees: 30.,
                cone_feather_percent: 0.,
                falloff: Falloff::None,
            },
            intensity_percent: -100.,
            ..Default::default()
        };
        let lamp = freeze(&[spot]).with_projection(id);
        assert_eq!(render(&lamp), [-0.75, -0.75, -0.75, 1.]);
        assert_eq!(
            render(&lamp.with_projection(geometry([1., 0., 1., 0., 1., 0.]))),
            [0.25, 0.25, 0.25, 1.]
        );
    }

    #[test]
    fn caustics_scene_soft_spot_is_not_quantized_by_flat_water_transport() {
        let first = SceneLightSample {
            source: SceneLightSource::Spot {
                position: [4., 4., 2.],
                target: [4., 4., 0.],
                cone_angle_degrees: 120.,
                cone_feather_percent: 75.,
                falloff: Falloff::Smooth { radius: 1., distance: 6. },
            },
            ..Default::default()
        };
        let input = [[1.; 4]; 64];
        let render = |strength| {
            let grade = CausticsGrade::new(CausticsParameters {
                caustics_strength: strength,
                ..freeze(&[]).parameters()
            })
            .unwrap()
            .with_scene_lighting(Arc::new(SceneLighting::freeze(&[first]).unwrap()))
            .with_projection(geometry(crate::IDENTITY_AFFINE));
            caustics_frame_f32(
                frame(8, 8, &input),
                &[None, Some(source(8, 8, &input)), None],
                &grade,
            )
            .unwrap()
        };
        let base = render(0.);
        assert!(base[27][0] > base[0][0]);
        assert_eq!(base, render(5.));
    }
}

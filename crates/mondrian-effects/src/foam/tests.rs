use super::*;
use crate::{
    AuxiliaryFloatFrame, AuxiliaryPolicy, AuxiliaryResolution, EffectColorDomain,
    EffectFloatFrameView, EffectValueFormat, EffectWorkingPrecision, IDENTITY_AFFINE,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling, TimelineTimeError};

fn settings() -> Controls {
    Controls {
        position: Vec2::splat(128.),
        scale_producer: true,
        producer_x: 0.03,
        producer_y: 0.03,
        rate: 1.,
        size: 0.5,
        variation: 0.5,
        life: 300.,
        growth: 0.09999,
        strength: 10.,
        wind: 0.5,
        wind_angle: 90.,
        turbulence: 0.5,
        wobble: 0.04999,
        repulsion: 1.,
        viscosity: 0.09999,
        stickiness: 0.75,
        zoom: 1.,
        composite_size: 1.,
        reflection_mix: 0.8,
        contrast: 5.,
        seed: 1.,
        ..Controls::default()
    }
}
fn look() -> Appearance {
    Appearance {
        blend: Blend::Over,
        texture: Texture::Soap,
        orientation: Orientation::Velocity,
        flow_fit: FlowFit::Stretch,
        quality: Quality::Fine,
    }
}
fn time(n: i64, d: i64) -> TimelineTime {
    TimelineTime::new(n, d).unwrap()
}
fn solve(
    bank: &Cache,
    origin: TimelineTime,
    elapsed: TimelineTime,
    c: Controls,
    appearance: Appearance,
) -> Result<FoamGrade, FoamError> {
    #[derive(Debug)]
    enum Failure {
        Time,
        Sim(FoamError),
    }
    impl From<FoamError> for Failure {
        fn from(e: FoamError) -> Self {
            Self::Sim(e)
        }
    }
    impl From<TimelineTimeError> for Failure {
        fn from(_: TimelineTimeError) -> Self {
            Self::Time
        }
    }
    simulate(
        bank,
        Environment { origin, geometry: None },
        origin.checked_add(elapsed).unwrap(),
        appearance,
        [0.2126, 0.7152, 0.0722],
        |_| Ok::<_, Failure>(c),
    )
    .map_err(|e| match e {
        Failure::Sim(e) => e,
        Failure::Time => panic!("clock failed"),
    })
}
fn grade(c: Controls) -> FoamGrade {
    solve(&Cache::new(0), TimelineTime::ZERO, time(1, 1), c, look()).unwrap()
}
fn view(pixels: &[[f32; 4]], w: u32) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(w, pixels.len() as u32 / w),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    )
}

#[test]
fn foam_checkpoints_are_seek_order_independent_at_fractional_times() {
    let bank = Cache::new(2 << 20);
    let origin = time(121_000_001, 3);
    for n in [120, 31, 61, 120, 240, 19, 37, 121, 239, 121, 0] {
        let now = time(n, 120);
        let captured = solve(&bank, origin, now, settings(), look()).unwrap();
        assert_eq!(
            captured,
            solve(&Cache::new(0), TimelineTime::ZERO, now, settings(), look()).unwrap()
        );
        assert!(captured.bubble_count() > 0);
    }
    let env = Environment { origin, geometry: None };
    assert!(bank.restore(&env, 120).is_some());
    assert!(bank.restore(&Environment { origin: TimelineTime::ZERO, ..env }, 120).is_none());
}

#[test]
fn foam_seed_birth_life_and_collision_controls_are_not_render_only() {
    let c = settings();
    let base = grade(c);
    assert_eq!(base, grade(c));
    for changed in [
        Controls { seed: 7., ..c },
        Controls { strength: 0., ..c },
        Controls { bounce: 5., ..c },
        Controls { repulsion: 0., ..c },
        Controls { stickiness: 0., ..c },
        Controls { wind_angle: 180., ..c },
        Controls { speed: 1., ..c },
        Controls { viscosity: 4., ..c },
        Controls { turbulence: 0., ..c },
    ] {
        assert_ne!(base, grade(changed));
    }
    assert_eq!(grade(Controls { rate: 0., ..c }).bubble_count(), 0);
    assert_eq!(grade(Controls { life: 0., ..c }).bubble_count(), 0);
    let low = solve(
        &Cache::new(0),
        TimelineTime::ZERO,
        time(1, 1),
        c,
        Appearance { quality: Quality::Standard, ..look() },
    )
    .unwrap();
    assert_ne!(base.discs, low.discs);
}

#[test]
fn foam_coverage_and_materials_ignore_hidden_texture_rgb() {
    let src = vec![[9., -2., 4., 0.]; 64 * 48];
    let zero = vec![[0.; 4]; 64 * 48];
    let mut g = grade(Controls { composite_size: 4., ..settings() });
    let render = |g: &FoamGrade, texture: Option<AuxiliaryFloatFrame<'_>>| {
        foam_frame_f32(view(&src, 64), &[texture, None, None], g).unwrap()
    };
    let hidden = AuxiliaryFloatFrame {
        frame: view(&src, 64),
        policy: AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        transform: IDENTITY_AFFINE,
    };
    assert_eq!(render(&g, Some(hidden)), src);
    g.appearance.blend = Blend::Isolate;
    assert_eq!(render(&g, Some(hidden)), zero);
    let mut fingerprints = Vec::new();
    for texture in [
        Texture::Pearl,
        Texture::Glass,
        Texture::Soap,
        Texture::Mist,
        Texture::Ice,
        Texture::Amber,
        Texture::Emerald,
        Texture::Sapphire,
        Texture::Copper,
        Texture::Ink,
        Texture::Chalk,
        Texture::Neon,
        Texture::Opal,
        Texture::Smoke,
        Texture::Honey,
        Texture::Coral,
        Texture::Mercury,
        Texture::Ring,
        Texture::Solid,
    ] {
        g.appearance.texture = texture;
        let image = render(&g, None);
        assert!(image.iter().any(|px| px[3] > 0.));
        assert!(image.iter().flatten().all(|v| v.is_finite()));
        assert!(!fingerprints.contains(&image));
        fingerprints.push(image);
    }
}

#[test]
fn foam_current_flow_respects_coverage_fit_and_does_not_contaminate_state() {
    let src = vec![[0.; 4]; 96 * 96];
    let field = [[-2., 1., 0., 1.], [0.7, 0.4, 1., 0.5], [1., 1., 1., 1.]];
    let g = grade(Controls { composite_size: 4., contrast: 100., ..settings() });
    let raster = AuxiliaryFloatFrame {
        frame: view(&field, 3),
        policy: AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        transform: IDENTITY_AFFINE,
    };
    let render =
        |g: &FoamGrade, flow| foam_frame_f32(view(&src, 96), &[None, None, flow], g).unwrap();
    let still = render(&g, None);
    let warp = render(&g, Some(raster));
    assert_ne!(still, warp);
    let mut centered = g.clone();
    centered.appearance.flow_fit = FlowFit::Center;
    assert_ne!(warp, render(&centered, Some(raster)));
    assert_eq!(still, render(&g, None));
    assert_eq!(warp, render(&g, Some(raster)));
}

#[test]
fn foam_index_is_ordered_and_limits_extreme_work_and_cancellation() {
    let mut g = grade(settings());
    let extent = EffectFrameExtent::new(4096, 2160);
    let tiles = g.tiles(extent, ImageSampling::UNIT_SQUARE, [None; 3]).unwrap();
    assert!(
        g.scratch_bytes(extent).unwrap()
            >= size_of_val(tiles.bins()) + size_of_val(tiles.records())
    );
    for offsets in tiles.bins()[..tiles.bins()[0] as usize].windows(2) {
        let list = &tiles.bins()[offsets[0] as usize..offsets[1] as usize];
        assert!(list.windows(2).all(|w| w[0] < w[1]));
    }
    let pixels = vec![[0.; 4]; 64 * 64];
    let mut calls = 0;
    let e = apply_controlled(view(&pixels, 64), &[None; 3], &g, &mut || {
        calls += 1;
        if calls == 3 {
            Err(crate::EffectFloatExecutionError::Foam(FoamError::Budget))
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    assert!(matches!(
        e,
        crate::EffectFloatExecutionError::Foam(FoamError::Budget)
    ));
    assert_eq!(calls, 3);
    assert_eq!(
        solve(
            &Cache::new(1024),
            TimelineTime::ZERO,
            time(7201, 1),
            settings(),
            look()
        ),
        Err(FoamError::Budget)
    );
    let d = Disc { center: Vec2::ZERO, ..g.discs[0] };
    g.discs = vec![d; 513].into_boxed_slice();
    assert!(matches!(
        g.tiles(extent, ImageSampling::UNIT_SQUARE, [None; 3]),
        Err(FoamError::Budget)
    ));
}

#[test]
fn foam_subframe_does_not_publish_or_preempt_the_next_birth() {
    let c = Controls { rate: 2., ..settings() };
    let bank = Cache::new(1 << 20);
    let zero = TimelineTime::ZERO;
    let before = solve(&bank, zero, time(999_999_999, 60_000_000_000), c, look()).unwrap();
    assert_eq!(before.bubble_count(), 2);
    assert!(bank.restore(&Environment { origin: zero, geometry: None }, 1).is_none());
    let after = solve(&bank, zero, time(1, 60), c, look()).unwrap();
    assert_eq!(after.bubble_count(), 3);
    assert_eq!(
        before,
        solve(&bank, zero, time(999_999_999, 60_000_000_000), c, look()).unwrap()
    );
}

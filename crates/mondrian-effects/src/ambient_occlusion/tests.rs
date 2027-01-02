use super::*;
use camera::{Camera, Eye, Intrinsics};

fn settings(composite: bool) -> Settings {
    Settings {
        camera: CameraRequest {
            camera: Camera::FromFile,
            eye: Eye::Default,
            composite,
        },
        kernel: Kernel::Uniform,
        radius: 5.,
        samples: 2000,
        gamma: 1.,
        lift: 0.,
        tint: [1.; 3],
    }
}

fn fixture(z: impl Fn(u32, u32) -> f32) -> Vec<[f32; 4]> {
    let p = Intrinsics::new(32., 23., 16., 12.).unwrap();
    (0..32 * 24).map(|i| p.sample(i % 32, i / 32, z(i % 32, i / 32))).collect()
}

fn render(surface: &integrate::Surface<'_>, at: [u32; 2], settings: Settings) -> [f32; 4] {
    let g = AmbientOcclusionGrade::new(settings).unwrap();
    let mut pixel = [-3., 1., 4., 0.00001];
    surface
        .shade(at, &mut pixel, settings, &g.disk(), &mut || Ok::<_, ()>(()))
        .unwrap();
    pixel
}

#[test]
fn ambient_occlusion_neutral_plane_and_sloped_plane_do_not_shadow_themselves() {
    for slope in [0., 0.2, -0.25] {
        let pixels = fixture(|x, _| 12. / (1. + slope * (x as f32 - 15.5) / 32.));
        let surface = integrate::Surface::new([32, 24], &pixels).unwrap();
        for point in [[0, 0], [31, 23], [15, 12]] {
            assert_eq!(render(&surface, point, settings(false)), [1.; 4]);
            assert_eq!(
                render(&surface, point, settings(true)),
                [-3., 1., 4., 0.00001]
            );
        }
    }
}

#[test]
fn ambient_occlusion_validates_depth_and_occludes_only_nearby_corners() {
    for depth in [0., f32::INFINITY, f32::NAN, 1., 1000., f32::MAX, 10.] {
        let pixels = fixture(|x, _| if x < 16 { depth } else { 12. });
        let surface = integrate::Surface::new([32, 24], &pixels).unwrap();
        let shadow = render(&surface, [16, 12], settings(false));
        if depth == 10. {
            assert!(shadow[0] < 0.9 && shadow[0] > 0.5);
            let value = render(
                &surface,
                [16, 12],
                Settings { tint: [0., 1., 0.5], ..settings(true) },
            );
            assert_eq!(value[0], -3.);
            assert_eq!(value[1], shadow[0]);
            assert_eq!(value[2], 4. * (1. - 0.5 * (1. - shadow[0])));
            assert_eq!(value[3], 0.00001);
        } else {
            assert_eq!(shadow, [1.; 4]);
            if !depth.is_normal() {
                assert_eq!(render(&surface, [8, 12], settings(false)), [0.; 4]);
                assert_eq!(
                    render(&surface, [8, 12], settings(true)),
                    [-3., 1., 4., 0.00001]
                );
            }
        }
    }
}

#[test]
fn ambient_occlusion_retains_the_authored_sample_count_and_checks_cancellation() {
    let pixels = fixture(|x, _| if x < 16 { 10. } else { 12. });
    let surface = integrate::Surface::new([32, 24], &pixels).unwrap();
    for n in [1, 2000, MAX_SAMPLES] {
        let g = AmbientOcclusionGrade::new(Settings { samples: n, ..settings(false) }).unwrap();
        let table = g.disk();
        assert_eq!(table.len(), n as usize + 16);
        assert_eq!(g.scratch_bytes(), std::mem::size_of_val(&table[..]) as u64);
        let mut pixel = [0.; 4];
        let mut calls = 0;
        surface
            .shade([16, 12], &mut pixel, g.settings(), &table, &mut || {
                calls += 1;
                Ok::<_, ()>(())
            })
            .unwrap();
        assert_eq!(calls, n.div_ceil(512));
        assert_eq!(
            surface.shade([16, 12], &mut pixel, g.settings(), &table, &mut || Err(
                "cancel"
            )),
            Err("cancel")
        );
    }
    for invalid in [
        Settings { samples: MAX_SAMPLES + 1, ..settings(false) },
        Settings { radius: f32::NAN, ..settings(true) },
        Settings { gamma: 0., ..settings(true) },
    ] {
        assert!(AmbientOcclusionGrade::new(invalid).is_err());
    }
}

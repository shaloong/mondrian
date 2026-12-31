use super::*;

const NEUTRAL: HdrCorrection = HdrCorrection {
    exposure_stops: 0.,
    saturation: 1.,
    balance: [0.; 3],
};

fn narrow_highlights() -> Wheels {
    let mut zones = [NEUTRAL; 4];
    zones[3].exposure_stops = 4.;
    Wheels { white: 1000., span: 100., zones }
}

#[test]
fn narrow_highlights_at_peak_white_reach_the_exact_endpoint_and_preserve_extended_values() {
    let grade = narrow_highlights().prepare(WorkingColorSpace::LinearRec2020);
    let [_, _, white, peak] = grade.luminance_anchors().unwrap();
    assert_eq!([white, peak], [10., 11.]);
    // A uniform EV table over 24 stops would interpolate through a mere
    // three cells here and miss the +4 EV plateau at exactly 1100 nits.
    for (y, expected, tolerance) in [(10., 10., 1e-5), (10.5, 42., 0.005), (11., 176., 1e-4)] {
        let got = grade.apply([y; 3]);
        assert!(
            got.into_iter().all(|v| (v - expected).abs() < tolerance),
            "{y} -> {got:?}"
        );
    }
    let signed = [50., 14., -0.000_001];
    assert_eq!(grade.apply(signed), signed.map(|v| 16. * v));
    assert_eq!(grade.apply([f32::MAX; 3]), [f32::MAX; 3]);
    assert_eq!(
        grade.apply([f32::INFINITY, 2., 3.]),
        [f32::INFINITY, 2., 3.]
    );
}

#[test]
fn wheel_axis_changes_replay_identity_even_if_the_sample_bytes_match() {
    let wheels = narrow_highlights();
    let space = WorkingColorSpace::LinearRec709;
    let grade = wheels.prepare(space);
    let bytes = std::mem::size_of_val(grade.samples());
    assert_eq!(bytes, 16_384);
    assert!(grade.retained_bytes_estimate() >= std::mem::size_of::<PreparedHdrGrading>() + bytes);
    for moved in [
        Wheels { white: 100., ..wheels },
        Wheels { span: 10_000., ..wheels },
    ] {
        let next = moved.prepare(space);
        assert_eq!(grade.samples(), next.samples());
        assert_ne!(grade.semantic_fingerprint(), next.semantic_fingerprint());
        assert_ne!(grade.apply([10.5; 3]), next.apply([10.5; 3]));
    }
}

#[test]
fn wheel_centres_isolate_chroma_and_hold_neutral_luminance_in_each_working_space() {
    for space in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ] {
        for (key, _) in WHEEL_KEYS {
            let wheels = Wheels::read(
                true,
                |id| {
                    Ok(if matches!(id, "wheels_hdr_white" | "hdr_range") {
                        100.
                    } else {
                        0.
                    })
                },
                |id| {
                    Ok(if key == id {
                        [1., 0., 0., 0.]
                    } else {
                        [0.25; 4]
                    })
                },
            )
            .unwrap()
            .unwrap();
            let grade = wheels.prepare(space);
            assert_eq!(
                grade.luminance_coefficients(),
                space.luminance_coefficients()
            );
            for ((id, _), y) in WHEEL_KEYS.into_iter().zip(grade.luminance_anchors().unwrap()) {
                let rgb = grade.apply([y; 3]);
                let [r, g, b] = rgb;
                if id == key {
                    assert!(r > g);
                    assert_eq!(g, b);
                    assert!((r / g - 2.).abs() < 2e-6);
                } else {
                    assert!(rgb.into_iter().all(|c| (c - y).abs() < 2e-6));
                }
                let output_y: f32 =
                    rgb.into_iter().zip(space.luminance_coefficients()).map(|(a, b)| a * b).sum();
                assert!(
                    (output_y - y).abs() < 2e-6,
                    "{space:?} {key} {y} -> {rgb:?}"
                );
            }
        }
    }
}

#[test]
fn neutral_swatch_and_disabled_palettes_allocate_no_table_but_validate_every_input() {
    let default_number = |key| {
        Ok(if matches!(key, "wheels_hdr_white" | "hdr_range") {
            100.
        } else {
            0.
        })
    };
    for grey in [0., 0.25, 1.] {
        assert_eq!(
            Wheels::read(true, default_number, |_| Ok([grey; 4])).unwrap(),
            None
        );
    }
    assert_eq!(
        Wheels::read(false, default_number, |_| Ok([1., 0., 0., 1.])).unwrap(),
        None
    );
    assert!(Wheels::read(false, default_number, |_| Ok([f32::NAN; 4])).is_err());
    for (name, value) in [
        ("wheels_hdr_white", 1001.),
        ("hdr_range", 99.),
        ("specular_exposure", 4.01),
    ] {
        assert!(Wheels::read(
            false,
            |key| if key == name {
                Ok(value)
            } else {
                default_number(key)
            },
            |_| Ok([1.; 4])
        )
        .is_err());
    }
}

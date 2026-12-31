use super::*;
use crate::{
    AuxiliaryPolicy, AuxiliaryResolution, EffectColorDomain, EffectFloatFrameView,
    EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling};

fn plane(width: u32, height: u32, pixels: &[[f32; 4]]) -> AuxiliaryFloatFrame<'_> {
    AuxiliaryFloatFrame::new(
        EffectFloatFrameView::new(
            EffectFrameExtent::new(width, height),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            pixels,
        ),
        AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
    )
}

#[test]
fn depth_matte_includes_exact_threshold_and_inverts_only_measured_samples() {
    let hard = DataMatteGrade::depth(3., 0., false).unwrap();
    let soft = DataMatteGrade::depth(3., 2., false).unwrap();
    let invert = DataMatteGrade::depth(3., -2., true).unwrap();
    let data = [0., 2., 2.5, 3., 3.5, 4., f32::MAX].map(|z| [z, 0., 0., 1.]);
    assert_eq!(hard.plane(), PlaneKind::Depth);
    assert_eq!(soft.scratch_bytes(4096), 0);
    assert_eq!(soft.required_input_halo_pixels(), 0);
    assert_eq!(
        data.map(|p| hard.selection(p).unwrap()),
        [1., 1., 1., 1., 0., 0., 0.]
    );
    for (p, expected) in data.into_iter().zip([1., 1., 0.84375, 0.5, 0.15625, 0., 0.]) {
        assert_eq!(soft.selection(p), Some(expected));
        assert_eq!(invert.selection(p), Some(1. - expected));
    }
    for p in [
        [0.; 4],
        [-1., 0., 0., 1.],
        [f32::INFINITY, 0., 0., 1.],
        [f32::NAN, 0., 0., 1.],
    ] {
        assert_eq!(invert.selection(p), None);
    }
    let tiny = f32::from_bits(1);
    assert_eq!(
        DataMatteGrade::depth(tiny, tiny, false).unwrap().selection([tiny, 0., 0., 1.]),
        Some(0.5)
    );
}

#[test]
fn id_matte_uses_both_halves_and_nearest_centers_without_touching_hidden_rgb() {
    let data = [
        [0., 0., 0.7, 1.],
        [7., 0., 0.25, 1.],
        [7., 1., 0.5, 1.],
        [7., 0., 0., 1.],
        [0.; 4],
        [3., 0., 1., 1.],
    ];
    let input = [-0.5, 2.25, 0.1, 0.4];
    let kind = PlaneKind::MaterialId { coverage: true };
    for (invert, expected) in [
        (false, [0., 0.1, 0., 0., 0., 0.]),
        (true, [0.4, 0.3, 0.4, 0.4, 0., 0.4]),
    ] {
        let grade = DataMatteGrade::id(kind, 7, 0., invert).unwrap();
        let mut output = [input; 6];
        assert!(data_matte_frame_f32(
            &mut output,
            6,
            1,
            plane(6, 1, &data),
            grade
        ));
        assert_eq!(output.map(|p| p[3]), expected);
        assert!(output.iter().all(|p| p[..3] == input[..3]));
        let mut half = [input; 3];
        assert!(data_matte_frame_f32(
            &mut half,
            3,
            1,
            plane(6, 1, &data),
            grade
        ));
        assert_eq!(half, [output[1], output[3], output[5]]);
    }
    let id = DataMatteGrade::id(PlaneKind::ObjectId { coverage: false }, 7, 0., false).unwrap();
    assert_eq!(id.selection(data[3]), Some(1.));
    assert_eq!(id.selection([7.5, 0., 1., 1.]), None);
    assert_eq!(id.selection([7., 65536., 1., 1.]), None);
    assert_eq!(id.selection([7., 1., 1., 1.]), Some(0.));
    assert_eq!(id.selection([7., 0., 1., 0.]), None);
}

#[test]
fn id_matte_fractional_and_maximum_feathers_match_direct_area_in_cropped_tiles() {
    let (w, h) = (13usize, 7usize);
    let data = (0..w * h)
        .map(|i| {
            if i == 31 {
                [0.; 4]
            } else {
                [(i % 3) as f32, 0., (i % 7) as f32 / 6., 1.]
            }
        })
        .collect::<Vec<_>>();
    let aux = plane(w as u32, h as u32, &data);
    for radius in [0.25, 1., 2.5, 3.75, 32000.] {
        let grade =
            DataMatteGrade::id(PlaneKind::ObjectId { coverage: true }, 1, radius, true).unwrap();
        assert_eq!(grade.required_input_halo_pixels(), radius.ceil() as u32);
        assert_eq!(grade.scratch_bytes(4096), 65536);
        let original = [0.1, 0.2, 0.3, 1.];
        let mut output = vec![original; w * h];
        assert!(data_matte_frame_f32(
            &mut output,
            w as u32,
            h as u32,
            aux,
            grade
        ));
        for (i, p) in output.iter().enumerate() {
            let mut n = 0.;
            let mut den = 0.;
            for (j, datum) in data.iter().copied().enumerate() {
                let kernel = |delta: usize| (f64::from(radius) + 1. - delta as f64).clamp(0., 1.);
                let weight = kernel((i % w).abs_diff(j % w)) * kernel((i / w).abs_diff(j / w));
                n += weight * f64::from(grade.selection(datum).unwrap_or(0.));
                den += weight;
            }
            let expected = if data[i][3] == 0. { 0. } else { n / den };
            assert!((f64::from(p[3]) - expected).abs() < 2e-7, "{radius} at {i}");
        }
        let mut tile = [original; 15];
        let region = EffectRasterRegion::new(w as u32, h as u32, 4, 2, 5, 3);
        assert!(apply_data_matte_auxiliary_region_controlled(
            &mut tile,
            region,
            aux,
            grade,
            &mut || Ok::<_, ()>(())
        )
        .unwrap());
        for (i, p) in tile.iter().enumerate() {
            assert_eq!(p, &output[(i / 5 + 2) * w + i % 5 + 4]);
        }
    }
}

#[test]
fn data_matte_rejects_invalid_parameters_and_geometry_before_writing() {
    let grade = DataMatteGrade::id(PlaneKind::ObjectId { coverage: false }, 1, 3., false).unwrap();
    assert_eq!(
        DataMatteGrade::depth(f32::NAN, 0., false),
        Err(DataMatteError::InvalidDepth)
    );
    assert_eq!(
        DataMatteGrade::depth(1., f32::INFINITY, false),
        Err(DataMatteError::InvalidFeather)
    );
    assert_eq!(
        DataMatteGrade::id(PlaneKind::Depth, 0, 0., false),
        Err(DataMatteError::InvalidPlane)
    );
    assert_eq!(
        DataMatteGrade::id(grade.plane(), 32001, 0., true),
        Err(DataMatteError::InvalidId)
    );
    for width in [-1., 32001., f32::NAN, f32::INFINITY] {
        assert_eq!(
            DataMatteGrade::id(grade.plane(), 0, width, true),
            Err(DataMatteError::InvalidFeather)
        );
    }
    let source = [[0., 0., 1., 1.]; 4];
    let mut output = source;
    let mut data = plane(2, 2, &source);
    assert!(!data_matte_frame_f32(&mut output, 3, 2, data, grade));
    assert!(!data_matte_frame_f32(
        &mut output,
        2,
        2,
        plane(3, 2, &source),
        grade
    ));
    data.transform[2] = 0.01;
    assert!(!data_matte_frame_f32(&mut output, 2, 2, data, grade));
    assert_eq!(output, source);
    let mut checkpoints = 0;
    let canceled = apply_data_matte_auxiliary_controlled(
        &mut output,
        2,
        2,
        plane(2, 2, &source),
        grade,
        &mut || {
            checkpoints += 1;
            if checkpoints == 3 {
                Err(())
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(canceled, Err(()));
    assert_eq!(output, source);
}

#[test]
fn id_matte_fractional_edges_and_transparency_hold_on_long_lines() {
    let grade =
        DataMatteGrade::id(PlaneKind::MaterialId { coverage: true }, 32000, 1.5, false).unwrap();
    let mut data = vec![[3., 0., 0., 1.]; 4097];
    data[4096] = [32000., 0., 1., 1.];
    for (width, height) in [(4097, 1), (1, 4097)] {
        let mut output = vec![[0.3, -0.7, 2.5, 1.]; 4097];
        output[4096][3] = 0.;
        output[4095][3] = 1e-6;
        assert!(data_matte_frame_f32(
            &mut output,
            width,
            height,
            plane(width, height, &data),
            grade
        ));
        assert_eq!(output[4096], [0.3, -0.7, 2.5, 0.]);
        assert!((output[4095][3] - 1e-6 / 3.5).abs() < 1e-12);
        assert_eq!(output[4094][3], 0.125);
        assert!(output[..4094].iter().all(|pixel| pixel[3] == 0.));
    }
}

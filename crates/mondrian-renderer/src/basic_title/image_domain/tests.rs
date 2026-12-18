use super::*;
use crate::basic_title::{BasicTitleRasterDiagnostics, BasicTitleRasterIdentity};
use mondrian_core::ColorFrameAlpha;

fn crop(origin: [i32; 2], size: [u32; 2]) -> BasicTitleRasterFrame {
    BasicTitleRasterFrame {
        sampled_origin: origin,
        sampled_scale: 1.,
        identity: BasicTitleRasterIdentity([7; 32]),
        diagnostics: BasicTitleRasterDiagnostics {
            requested_family: String::new(),
            resolved_postscript_name: String::new(),
            resolved_weight: 400,
            face_fingerprint: [9; 32],
            glyphs: 1,
            cache_hit: false,
        },
        frame: CpuColorFrame::working(WorkingRgbaF32Frame {
            width: size[0],
            height: size[1],
            sampling: ImageSampling::UNIT_SQUARE,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: WorkingColorSpace::LinearRec709,
            data: vec![[2., -0.25, 1.5, 0.6]; (size[0] * size[1]) as usize],
        }),
    }
}

#[test]
fn title_union_refuses_foreign_sampling_space_and_outside_crops() {
    let a = crop([-4, 2], [3, 2]);
    let b = crop([2, -3], [2, 3]);
    assert!(BasicTitleImageDomain::from_rasters([]).is_err());
    let domain = BasicTitleImageDomain::from_rasters([&a, &b]).unwrap();
    assert_eq!(domain.origin(), [-4, -3]);
    assert_eq!(domain.extent(), EffectFrameExtent::new(8, 7));
    let outside = crop([-5, 2], [1, 1]);
    let mut admitted = false;
    assert!(domain
        .materialize::<BasicTitleRasterError>(
            &outside,
            |_| {
                admitted = true;
                Ok(())
            },
            || Ok(())
        )
        .is_err());
    assert!(
        !admitted,
        "foreign geometry is refused before pixel allocation"
    );
    let mut wrong_density = b.clone();
    wrong_density.sampled_scale = 0.5;
    assert!(BasicTitleImageDomain::from_rasters([&a, &wrong_density]).is_err());
    let mut wrong_space = b;
    let mut pixels = wrong_space.frame.rgba_f32().clone();
    pixels.color_space = WorkingColorSpace::LinearRec2020;
    wrong_space.frame = CpuColorFrame::working(pixels);
    assert!(BasicTitleImageDomain::from_rasters([&a, &wrong_space]).is_err());
    let far_a = crop([i32::MIN, 0], [1, 1]);
    let far_b = crop([i32::MAX, 0], [1, 1]);
    assert!(matches!(
        BasicTitleImageDomain::from_rasters([&far_a, &far_b]),
        Err(BasicTitleRasterError::RasterSizeOverflow)
    ));
}

#[derive(Debug)]
enum Refusal {
    Raster,
    Admission,
    Canceled,
}
impl From<BasicTitleRasterError> for Refusal {
    fn from(_: BasicTitleRasterError) -> Self {
        Self::Raster
    }
}

#[test]
fn title_union_obeys_admission_and_cooperative_cancellation() {
    let small = crop([-1, -1], [1, 1]);
    let large = crop([0, 0], [128, 128]);
    let domain = BasicTitleImageDomain::from_rasters([&small, &large]).unwrap();
    let mut checks = 0;
    let refused = domain.materialize::<Refusal>(
        &small,
        |_| Err(Refusal::Admission),
        || {
            checks += 1;
            Ok(())
        },
    );
    assert!(matches!(refused, Err(Refusal::Admission)));
    assert_eq!(checks, 1, "admission precedes allocation/copy");
    let mut checks = 0;
    let canceled = domain.materialize::<Refusal>(
        &small,
        |_| Ok(()),
        || {
            checks += 1;
            if checks >= 4 {
                Err(Refusal::Canceled)
            } else {
                Ok(())
            }
        },
    );
    assert!(matches!(canceled, Err(Refusal::Canceled)));
    assert_eq!(checks, 4, "cancellation is observed inside padding");
    let complete = domain.materialize::<Refusal>(&small, |_| Ok(()), || Ok(())).unwrap();
    assert_eq!(complete.rgba_f32().data[0], small.frame.rgba_f32().data[0]);
    assert!(complete.rgba_f32().data[1..].iter().all(|p| *p == [0.; 4]));
}

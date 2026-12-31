use super::*;
use crate::{
    AuxiliaryFloatFrame, AuxiliaryPolicy, AuxiliaryResolution, EffectColorDomain,
    EffectFloatFrameView, EffectFrameExtent, EffectProjectGeometry, EffectValueFormat,
    EffectWorkingPrecision,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling, SampleAspectRatio, TimelineTimeRange};

fn t(n: i64, d: i64) -> TimelineTime {
    TimelineTime::new(n, d).unwrap()
}
fn context(seconds: i64) -> EffectFrameContext {
    EffectFrameContext::new(
        Rational::FPS_25,
        EffectProjectGeometry::new(640, 480, SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(TimelineTime::ZERO, t(seconds, 1)).unwrap(),
    )
    .unwrap()
}
fn grade(max: f32, rate: f32, time: TimelineTime) -> TimeDisplacementGrade {
    TimeDisplacementGrade::new(
        max,
        rate,
        true,
        context(8000),
        time,
        [0.2126, 0.7152, 0.0722],
    )
    .unwrap()
    .unwrap()
}
fn frame(pixels: &[[f32; 4]]) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(pixels.len() as u32, 1),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    )
}
fn freeze(g: TimeDisplacementGrade, width: u32, rgba: &[[f32; 4]]) -> Result<DisplacementPlan> {
    DisplacementPlan::freeze(
        &g,
        EffectFrameExtent::new(width, 1),
        ImageSampling::UNIT_SQUARE,
        AuxiliaryFloatFrame::new(
            frame(rgba),
            AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        ),
        usize::MAX,
        || false,
    )
}
const DARK: [f32; 4] = [0., 0., 0., 1.];
const GRAY: [f32; 4] = [0.5, 0.5, 0.5, 1.];
const WHITE: [f32; 4] = [1.; 4];

#[test]
fn sparse_maximum_span_is_exact_without_visiting_empty_times() {
    let stamp = t(400001, 100);
    let plan = freeze(
        grade(3600., 3600., stamp),
        6,
        &[WHITE, DARK, GRAY, DARK, [17., -5., 2., 0.], WHITE],
    )
    .unwrap();
    assert_eq!(plan.samples().len(), 3);
    assert_eq!(plan.indices(), &[1, 3, 2, 4, 0, 5]);
    assert_eq!(plan.samples()[0].time(), t(40001, 100));
    assert_eq!(plan.samples()[1].time(), stamp);
    assert_eq!(plan.samples()[2].time(), t(760001, 100));
    assert_eq!(plan.samples()[2].retime().time_offset, t(3600, 1));
    assert!(plan.retained_bytes() < 1024);
    let budget = plan.cpu_working_set_bytes();
    assert!(matches!(
        plan.cpu_accumulator(budget - 1),
        Err(DisplacementError::Budget { .. })
    ));
    let mut output = plan.cpu_accumulator(budget).unwrap();
    for (index, sample) in plan.samples().iter().enumerate() {
        let source = std::array::from_fn::<_, 6, _>(|i| [index as f32, -4., i as f32, 0.]);
        output.push(sample.time(), frame(&source), || false).unwrap();
    }
    let result = output.finish(|| false).unwrap();
    for (i, j) in [2., 0., 1., 0., 1., 2.].into_iter().enumerate() {
        assert_eq!(result[i], [j, -4., i as f32, 0.]);
    }
}

#[test]
fn exact_phase_and_half_open_end_survive_reverse_and_fractional_rates() {
    let g = grade(-2., 8., t(7999, 1));
    let plan = freeze(g, 4, &[WHITE, DARK, GRAY, [0., 0., 0., 0.5]]).unwrap();
    assert_eq!(plan.indices(), &[0, 2, 1, 3]);
    assert_eq!(plan.samples()[0].time(), t(7997, 1));
    assert_eq!(plan.samples()[2].time(), t(63999, 8));
    let phase = t(1, 123);
    let plan = freeze(grade(1., 23.5, phase), 2, &[WHITE, DARK]).unwrap();
    assert_eq!(plan.samples()[0].time(), phase);
    assert_eq!(
        plan.samples()[1].time(),
        phase.checked_add(t(46, 47)).unwrap()
    );
    assert_eq!(
        grade(1., 1., t(1, 1)).tick([0.75, 0.75, 0.75, 1.]).unwrap(),
        1
    );
    assert_eq!(
        grade(1., 1., t(1, 1)).tick([0.25, 0.25, 0.25, 1.]).unwrap(),
        -1
    );
}

#[test]
fn map_grid_association_preserves_clear_edges_and_exact_pixel_centers() {
    let mut g = grade(1., 4., t(1, 1));
    let stretched = freeze(g, 3, &[WHITE]).unwrap();
    assert_eq!(stretched.indices(), &[0, 1, 2]);
    assert_eq!(stretched.samples()[0].time(), t(2, 1));
    g.stretch = false;
    let centered = freeze(g, 3, &[WHITE]).unwrap();
    assert_eq!(centered.indices(), &[0, 2, 1]);
    assert_eq!(centered.samples()[0].time(), t(1, 1));
    assert_ne!(centered.fingerprint(), stretched.fingerprint());
    g.stretch = true;
    let associated = freeze(g, 1, &[WHITE, [-55., -4., 0., 0.]]).unwrap();
    assert_eq!(associated.samples()[0].time(), t(3, 2));
    let mut affine =
        AuxiliaryFloatFrame::new(frame(&[WHITE, DARK]), AuxiliaryPolicy::MATCH_PRIMARY);
    affine.transform = [-1., 0., 1., 0., 1., 0.];
    let reversed = DisplacementPlan::freeze(
        &g,
        EffectFrameExtent::new(2, 1),
        ImageSampling::UNIT_SQUARE,
        affine,
        usize::MAX,
        || false,
    )
    .unwrap();
    assert_eq!(reversed.indices(), &[0, 1]);
    let alternating: Vec<_> = (0..4097).map(|i| if i % 2 == 0 { WHITE } else { DARK }).collect();
    let exact = freeze(grade(3600., 3600., t(4000, 1)), 4097, &alternating).unwrap();
    assert_eq!(exact.samples().len(), 2);
    assert_eq!(exact.samples()[1].pixel_count(), 2049);
}

#[test]
fn actual_sample_limit_and_fallible_working_set_are_enforced_before_publish() {
    let g = grade(3600., 3600., t(4000, 1));
    let values = (0..513)
        .map(|i| {
            let x = i as f32 / 512.;
            [x, x, x, 1.]
        })
        .collect::<Vec<_>>();
    assert_eq!(
        freeze(g, 513, &values).unwrap_err(),
        DisplacementError::SampleLimit
    );
    assert_eq!(freeze(g, 512, &values[..512]).unwrap().samples().len(), 512);
    let map = AuxiliaryFloatFrame::new(frame(&values[..512]), AuxiliaryPolicy::MATCH_PRIMARY);
    let size = map.frame.extent();
    let needed = DisplacementPlan::freeze_working_set_bytes(size).unwrap();
    let run = |bytes, cancel| {
        DisplacementPlan::freeze(&g, size, ImageSampling::UNIT_SQUARE, map, bytes, || cancel)
    };
    assert!(matches!(
        run(needed - 1, false),
        Err(DisplacementError::Budget { .. })
    ));
    assert_eq!(run(needed, true).unwrap_err(), DisplacementError::Cancelled);
    let plan = run(needed, false).unwrap();
    let mut partial = plan.cpu_accumulator(usize::MAX).unwrap();
    assert_eq!(
        partial.push(plan.samples()[0].time(), map.frame, || true),
        Err(DisplacementError::Cancelled)
    );
    assert_eq!(partial.finish(|| false), Err(DisplacementError::Incomplete));
    let mut stale = plan.cpu_accumulator(usize::MAX).unwrap();
    assert_eq!(
        stale.push(plan.samples()[1].time(), map.frame, || false),
        Err(DisplacementError::Sequence)
    );
    assert_eq!(stale.finish(|| false), Err(DisplacementError::Incomplete));
}

#[test]
fn invalid_controls_missing_grid_and_unrepresentable_ranges_fail_closed() {
    let build = |max, rate, time| {
        TimeDisplacementGrade::new(max, rate, true, context(1), time, [1., 0., 0.])
    };
    assert_eq!(build(0., 60., t(0, 1)).unwrap(), None);
    assert_eq!(build(1., 0.009995, t(0, 1)).unwrap(), None);
    assert_eq!(
        build(f32::NAN, 30., t(0, 1)),
        Err(DisplacementError::Controls)
    );
    assert_eq!(
        build(1., 60., t(1, 1)),
        Err(DisplacementError::OutsideOwner)
    );
    assert_eq!(
        DisplacementPlan::freeze_working_set_bytes(EffectFrameExtent::new(32769, 1)),
        Err(DisplacementError::InvalidImage)
    );
    assert_eq!(
        freeze(grade(1., 60., t(1, 1)), 1, &[[f32::NAN; 4]]).unwrap_err(),
        DisplacementError::InvalidMap
    );
}

#[test]
fn opaque_input_requires_unit_coverage_and_preserves_rgb() {
    let grade = grade(1., 60., t(1, 1));
    let extent = EffectFrameExtent::new(1, 1);
    let opaque = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::Opaque,
    );
    let grid = ImageSampling::UNIT_SQUARE;
    let run = |rgba: [f32; 4]| {
        let pixels = [rgba];
        let view = EffectFloatFrameView::new(extent, opaque, grid, &pixels);
        DisplacementPlan::freeze(
            &grade,
            extent,
            grid,
            AuxiliaryFloatFrame::new(view, AuxiliaryPolicy::MATCH_PRIMARY),
            usize::MAX,
            || false,
        )
    };
    assert_eq!(
        run([1., 1., 1., 0.]).unwrap_err(),
        DisplacementError::InvalidImage
    );
    let plan = run(GRAY).unwrap();
    let mut output = plan.cpu_accumulator(usize::MAX).unwrap();
    let pixels = [[3., -1., 0.5, 1.]];
    output
        .push(
            t(1, 1),
            EffectFloatFrameView::new(extent, opaque, grid, &pixels),
            || false,
        )
        .unwrap();
    assert_eq!(output.finish(|| false).unwrap(), pixels);
}

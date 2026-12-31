use super::*;
use crate::basic_title::{
    basic_title_raster_request_identity,
    tests::{evaluated, positioned_title},
    BasicTitleImageDomain, BasicTitleRasterFrame,
};
use mondrian_core::VectorMotionParameters;
use mondrian_core::{Color, Resolution, SampleAspectRatio, WorkingColorSpace};

const AUTHOR: Resolution = Resolution { width: 320, height: 180 };
const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;
const RATIO: SampleAspectRatio = SampleAspectRatio::SQUARE;

fn draw(
    r: &mut BasicTitleRasterizer,
    title: &EvaluatedBasicTitle,
    sampled: Resolution,
) -> BasicTitleRasterFrame {
    r.rasterize(title, AUTHOR, 0.1, sampled, SPACE, RATIO).unwrap()
}

#[test]
fn basic_title_reveal_keeps_the_complete_layout_for_raster_and_vector_text() {
    let mut owner = BasicTitleRasterizer::new();
    let mut title = evaluated("MMMM");
    title.font_size = 36.;
    title.horizontal_align = mondrian_core::BasicTitleHorizontalAlign::Center;
    for rotation in [0., 15.] {
        title.vector_transform = VectorMotionParameters { rotation, ..Default::default() }
            .project(AUTHOR, RATIO)
            .unwrap();
        let mut last_ink = 0;
        let mut left = None;
        for step in 0..=4 {
            title.reveal = step as f32 / 4.;
            let frame = draw(&mut owner, &title, AUTHOR);
            let ink = frame.frame().rgba_f32().data.iter().filter(|p| p[3] > 0.).count();
            if step == 0 {
                assert_eq!(ink, 0);
            } else {
                assert!(ink > last_ink);
                let x = frame.sampled_origin()[0];
                assert_eq!(x, *left.get_or_insert(x));
            }
            last_ink = ink;
        }
    }
}

#[test]
fn basic_title_shadow_angle_discriminates_plain_and_projected_raster_requests() {
    let mut owner = BasicTitleRasterizer::new();
    let mut title = evaluated("Ink");
    title.appearance.shadow_distance = 20.;
    title.appearance.shadow_softness = 1.;
    let request = |t: &EvaluatedBasicTitle| {
        basic_title_raster_request_identity(t, AUTHOR, 0.1, AUTHOR, SPACE, RATIO)
    };
    for rotation in [0., 25.] {
        title.vector_transform = VectorMotionParameters { rotation, ..Default::default() }
            .project(AUTHOR, RATIO)
            .unwrap();
        title.appearance.shadow_angle = 45.;
        let a = request(&title);
        let right = draw(&mut owner, &title, AUTHOR);
        title.appearance.shadow_angle = 225.;
        assert_ne!(a, request(&title));
        let left = draw(&mut owner, &title, AUTHOR);
        assert_ne!(left.identity(), right.identity());
        assert_ne!(
            left.sampled_source_to_author(),
            right.sampled_source_to_author()
        );
    }
}

#[test]
fn vector_motion_rotated_glyphs_and_positioned_lines_have_exact_request_identity() {
    let mut owner = BasicTitleRasterizer::new();
    let mut title = positioned_title();
    let original = draw(&mut owner, &title, AUTHOR);
    title.vector_transform = VectorMotionParameters {
        rotation: 360.,
        scale_width: 300.,
        ..Default::default()
    }
    .project(AUTHOR, RATIO)
    .unwrap();
    let identity = draw(&mut owner, &title, AUTHOR);
    assert_eq!(original.identity(), identity.identity());
    assert!(identity.diagnostics().cache_hit);
    title.vector_transform = VectorMotionParameters {
        rotation: -33.,
        scale: 165.,
        scale_width: -220.,
        uniform_scale: false,
        ..Default::default()
    }
    .project(AUTHOR, RATIO)
    .unwrap();
    let request = basic_title_raster_request_identity(&title, AUTHOR, 0.1, AUTHOR, SPACE, RATIO);
    assert!(!original.metadata().matches_request(request));
    let measured = owner
        .metadata_with_admission(&title, AUTHOR, 0.1, AUTHOR, SPACE, RATIO, |bytes| {
            assert_eq!(bytes, 0);
            Ok::<_, Error>(())
        })
        .unwrap();
    let mut grant = 0;
    let result =
        owner.rasterize_with_admission(&title, AUTHOR, 0.1, AUTHOR, SPACE, RATIO, |bytes| {
            grant = bytes;
            Err::<(), _>(Error::InvalidImageDomain { reason: "declined vector picture" })
        });
    assert!(matches!(
        result,
        Err(Error::InvalidImageDomain { reason: "declined vector picture" })
    ));
    let raster = draw(&mut owner, &title, AUTHOR);
    assert!(!raster.diagnostics().cache_hit);
    assert_eq!(raster.metadata(), measured);
    assert_eq!(grant, raster.retained_bytes());
    assert!(measured.matches_request(request));
    assert_eq!(raster.diagnostics().glyphs, original.diagnostics().glyphs);
    assert!(raster.frame().rgba_f32().data.iter().any(|p| p[3] > 0.));
    assert!(raster.frame().rgba_f32().data.iter().all(|p| p[3] <= 0.6));
    assert!(draw(&mut owner, &title, AUTHOR).diagnostics().cache_hit);
    let union = BasicTitleImageDomain::from_rasters([&original, &raster]).unwrap();
    assert_eq!(
        union,
        BasicTitleImageDomain::from_metadata([original.metadata(), measured]).unwrap()
    );
}

#[test]
fn vector_motion_small_glyph_enlargement_preserves_a_smooth_curve_and_open_counter() {
    let mut owner = BasicTitleRasterizer::new();
    let mut title = evaluated("O");
    title.font_size = 8.;
    title.vector_transform = VectorMotionParameters { scale: 3200., ..Default::default() }
        .project(AUTHOR, RATIO)
        .unwrap();
    let raster = draw(&mut owner, &title, AUTHOR);
    let frame = raster.frame().rgba_f32();
    assert!(frame.width > 64 && frame.height > 64);
    let mid = frame.height as usize / 2 * frame.width as usize + frame.width as usize / 2;
    assert_eq!(frame.data[mid], [0.; 4]);
    let area = frame.data.iter().filter(|p| p[3] == 1.).count();
    let partial = frame.data.iter().filter(|p| p[3] > 0. && p[3] < 1.).count();
    assert!(area > 200 && partial > 64);
    assert!(
        partial < 4 * (frame.width + frame.height) as usize,
        "coverage extends beyond a contour edge"
    );
    let half = draw(&mut owner, &title, Resolution { width: 160, height: 90 });
    let small = half.frame().rgba_f32();
    assert!((frame.width as i64 - i64::from(small.width) * 2).abs() <= 2);
    assert!((frame.height as i64 - i64::from(small.height) * 2).abs() <= 2);
    assert_ne!(half.identity(), raster.identity());
}

#[test]
fn vector_motion_retains_transformed_decoration_and_multiplies_opacity_once() {
    let mut owner = BasicTitleRasterizer::new();
    let mut title = evaluated("Ink");
    title.font_size = 30.;
    title.fill = Color { r: 2., g: -0.5, b: 0., a: 1. };
    title.appearance.stroke_color = Color { r: 0., g: 1., b: 0., a: 1. };
    title.appearance.stroke_width = 3.;
    title.appearance.background_color = Color { r: 0., g: 0., b: 1., a: 1. };
    title.appearance.background_opacity = 0.75;
    title.appearance.shadow_color = Color { r: 0., g: 0., b: 0., a: 1. };
    title.appearance.shadow_distance = 25.;
    title.appearance.shadow_softness = 5.;
    title.vector_transform = VectorMotionParameters {
        position: [-1.5, 2.],
        rotation: 39.,
        scale_width: 180.,
        uniform_scale: false,
        ..Default::default()
    }
    .project(AUTHOR, RATIO)
    .unwrap();
    let full = draw(&mut owner, &title, AUTHOR);
    assert!(full.sampled_origin()[0] < 0 && full.sampled_origin()[1] > 180);
    let data = &full.frame().rgba_f32().data;
    assert!(data.contains(&[2., -0.5, 0., 1.]));
    assert!(data.contains(&[0., 1., 0., 1.]));
    assert!(data.contains(&[0., 0., 1., 0.75]));
    assert!(data.iter().any(|p| p[3] > 0. && p[3] < 1. && p[..3] == [0.; 3]));
    assert_eq!(data[0], [0.; 4], "background must rotate with its outline");
    title.appearance.opacity = 0.25;
    let dim = draw(&mut owner, &title, AUTHOR);
    for (&[r, g, b, a], &p) in data.iter().zip(&dim.frame().rgba_f32().data) {
        assert_eq!(p, [r, g, b, a * 0.25]);
    }
    title.vector_transform = VectorMotionParameters { scale: 0., ..Default::default() }
        .project(AUTHOR, RATIO)
        .unwrap();
    assert_eq!(
        draw(&mut owner, &title, AUTHOR).frame().rgba_f32().data,
        [[0.; 4]]
    );
}

#[test]
fn vector_motion_scan_conversion_has_exact_half_open_edges_and_reflected_holes() {
    let mut work = Work::default();
    let style = decoration_style(&evaluated("X"));
    let mut path = path::Path::new(Projection([-1., 0., 4.25, 0., 1., 0.]), style, &mut work);
    path.glyph(
        &[
            Command::MoveTo([0, 0].into()),
            Command::LineTo([4, 0].into()),
            Command::LineTo([4, -3].into()),
            Command::LineTo([0, -3].into()),
            Command::Close,
            Command::MoveTo([1, -1].into()),
            Command::LineTo([1, -2].into()),
            Command::LineTo([3, -2].into()),
            Command::LineTo([3, -1].into()),
            Command::Close,
        ],
        [0., 0.],
    )
    .unwrap();
    let line = path.finish().unwrap().unwrap();
    assert_eq!(line.bounds.dimensions().unwrap(), (5, 3));
    let mut row = [0.; 5];
    scan::render(&line, [0.; 2], |x, y, [fill, _, _]| {
        if y == 1 {
            row[x] = fill;
        }
    })
    .unwrap();
    assert_eq!(row, [0.75, 0.25, 0., 0.75, 0.25]);
}

#[test]
fn vector_motion_oversized_projection_refuses_before_asking_for_pixels() {
    let mut title = evaluated("Oversized");
    title.font_size = 200.;
    title.vector_transform = VectorMotionParameters { scale: 10000., ..Default::default() }
        .project(AUTHOR, RATIO)
        .unwrap();
    let mut owner = BasicTitleRasterizer::new();
    let result =
        owner.rasterize_with_admission(&title, AUTHOR, 0.1, AUTHOR, SPACE, RATIO, |bytes| {
            assert_eq!(bytes, 0);
            Ok::<_, Error>(())
        });
    assert!(matches!(
        result,
        Err(Error::RasterBudgetExceeded { .. } | Error::VectorBudgetExceeded { .. })
    ));
    assert!(owner.cache.is_empty());
}

#[test]
fn vector_motion_rejects_invalid_layout_metrics_and_unbounded_text() {
    let mut title = positioned_title();
    title.vector_transform = VectorMotionParameters { rotation: 1., ..Default::default() }
        .project(AUTHOR, RATIO)
        .unwrap();
    let mut owner = BasicTitleRasterizer::new();
    title.positioned_lines[0].font_size = 0.;
    assert!(matches!(
        owner.rasterize(&title, AUTHOR, 0.1, AUTHOR, SPACE, RATIO),
        Err(Error::InvalidImageDomain { reason: "invalid title layout metrics" })
    ));
    title.positioned_lines[0].font_size = 12.;
    title.positioned_lines[0].text = "x".repeat(MAX_GROUP_TEXT_BYTES);
    assert!(matches!(
        owner.rasterize(&title, AUTHOR, 0.1, AUTHOR, SPACE, RATIO),
        Err(Error::VectorBudgetExceeded { resource: "group text bytes", .. })
    ));
    assert!(owner.cache.is_empty());
}

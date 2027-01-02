use super::*;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::Hash;
use std::hash::Hasher;

#[test]
fn pixel_burst_bands_preserve_all_fragment_order_and_atomic_publication() {
    let (width, height) = (39, 521);
    let grade = grade(|g| {
        g.grid_spacing = 7.5;
        g.force_center = [19.5, 256.];
        g.force = -137.;
        g.gravity = 0.;
        g.spinning = -211.;
        g.time_seconds = 0.5;
    });
    let input = patterned(width, height);
    let mut expected = vec![[0.; 4]; input.len()];
    let scene = Scene::new(width, height, &grade);
    let mut single = Band { start: 0, accum: &mut vec![[0.; 4]; input.len()] };
    for i in 0..scene.count {
        if let Some(piece) = scene.piece(i) {
            single.draw(&input, &scene, piece, &mut || Ok::<_, ()>(())).unwrap();
        }
    }
    single.publish(&input, &mut expected, width, &mut || Ok::<_, ()>(())).unwrap();
    let mut pixels = input.clone();
    let mut calls = 0;
    let changed = apply_pixel_burst_f32_controlled(&mut pixels, width, height, &grade, &mut || {
        calls += 1;
        Ok::<_, ()>(())
    })
    .unwrap();
    assert!(changed);
    assert_bits_eq(&pixels, &expected);
    let mut cancelled = input.clone();
    let mut remaining = calls - 1;
    assert!(matches!(
        apply_pixel_burst_f32_controlled(&mut cancelled, width, height, &grade, &mut || {
            remaining -= 1;
            if remaining == 0 {
                Err(())
            } else {
                Ok(())
            }
        }),
        Err(PixelBurstControlledError::Checkpoint(()))
    ));
    assert_bits_eq(&cancelled, &input);
}

#[test]
fn pixel_burst_packet_admits_exact_bytes_and_rejects_truncation() {
    use crate::EffectFrameExtent;
    let extent = EffectFrameExtent::new(4096, 2160);
    let still = grade(|g| g.grid_spacing = 1.);
    let packet = PixelBurstPacket::prepare(&still, extent, 176).unwrap();
    assert_eq!(packet.upload_bytes(), 176);
    assert_eq!(packet.coverage_work(), (0, 16 * 4096 * 2160));
    assert!(PixelBurstPacket::prepare(&still, extent, 175).is_none());
    for spacing in [25., 12.5] {
        let moving = grade(|g| {
            g.time_seconds = 0.125;
            g.grid_spacing = spacing;
        });
        let packet = PixelBurstPacket::prepare(&moving, extent, 128 << 20).unwrap();
        let bytes = packet.upload_bytes();
        assert!(bytes > 176);
        assert!(packet.coverage_work().0 > 0);
        assert_eq!(
            PixelBurstPacket::prepare(&moving, extent, bytes).unwrap(),
            packet
        );
        assert!(PixelBurstPacket::prepare(&moving, extent, bytes - 1).is_none());
        assert!(
            PixelBurstPacket::prepare(&moving, EffectFrameExtent::new(65536, 1), 128 << 20)
                .is_none()
        );
    }
}

type GradeMutation = (&'static str, Box<dyn Fn(&mut PixelBurstGrade)>);

#[derive(Clone, Copy)]
struct Args {
    force: f64,
    gravity: f64,
    spinning: f64,
    force_center: [f64; 2],
    direction_randomness: f64,
    speed_randomness: f64,
    grid_spacing: f64,
    object: u8,
    start_time: f64,
    time_seconds: f64,
    frame_rate: f64,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            force: PIXEL_BURST_DEFAULT_FORCE,
            gravity: PIXEL_BURST_DEFAULT_GRAVITY,
            spinning: PIXEL_BURST_DEFAULT_SPINNING,
            force_center: PIXEL_BURST_DEFAULT_FORCE_CENTER,
            direction_randomness: PIXEL_BURST_DEFAULT_DIRECTION_RANDOMNESS,
            speed_randomness: PIXEL_BURST_DEFAULT_SPEED_RANDOMNESS,
            grid_spacing: PIXEL_BURST_DEFAULT_GRID_SPACING,
            object: PIXEL_BURST_DEFAULT_OBJECT,
            start_time: PIXEL_BURST_DEFAULT_START_TIME,
            time_seconds: 0.0,
            frame_rate: PIXEL_BURST_STANDALONE_DEFAULT_FRAME_RATE,
        }
    }
}

fn new_from(args: Args) -> Result<PixelBurstGrade, PixelBurstError> {
    PixelBurstGrade::new(
        args.force,
        args.gravity,
        args.spinning,
        args.force_center,
        args.direction_randomness,
        args.speed_randomness,
        args.grid_spacing,
        args.object,
        args.start_time,
        args.time_seconds,
        args.frame_rate,
    )
}

fn edited(edit: impl FnOnce(&mut Args)) -> Result<PixelBurstGrade, PixelBurstError> {
    let mut args = Args::default();
    edit(&mut args);
    new_from(args)
}

fn grade(edit: impl FnOnce(&mut PixelBurstGrade)) -> PixelBurstGrade {
    let mut grade = PixelBurstGrade::default();
    edit(&mut grade);
    grade
}

fn hash_of(grade: &PixelBurstGrade) -> u64 {
    let mut hasher = DefaultHasher::new();
    grade.hash_signature(&mut hasher);
    hasher.finish()
}

fn close(actual: f64, expected: f64, tolerance: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{what}: actual {actual} expected {expected} tolerance {tolerance}"
    );
}

fn render(
    input: &[[f32; 4]],
    width: usize,
    height: usize,
    grade: &PixelBurstGrade,
) -> (Vec<[f32; 4]>, bool) {
    let mut output = vec![[7.0_f32; 4]; input.len()];
    let changed = pixel_burst_frame_f32(input, &mut output, width, height, grade).unwrap();
    (output, changed)
}

fn uniform(width: usize, height: usize, pixel: [f32; 4]) -> Vec<[f32; 4]> {
    vec![pixel; width * height]
}

fn patterned(width: usize, height: usize) -> Vec<[f32; 4]> {
    let mut pixels = vec![[0.0_f32; 4]; width * height];
    for y in 0..height {
        for x in 0..width {
            let alpha = [0.0_f32, 0.25, 0.5, 1.0][(x + 2 * y) % 4];
            pixels[y * width + x] = [
                (x as f32 + 0.5) / width as f32,
                (y as f32 + 0.25) / height as f32,
                0.25 + ((x * 3 + y) % 7) as f32 * 0.25,
                alpha,
            ];
        }
    }
    pixels
}

fn bits(pixels: &[[f32; 4]]) -> Vec<[u32; 4]> {
    pixels
        .iter()
        .map(|pixel| {
            [
                pixel[0].to_bits(),
                pixel[1].to_bits(),
                pixel[2].to_bits(),
                pixel[3].to_bits(),
            ]
        })
        .collect()
}

fn assert_bits_eq(actual: &[[f32; 4]], expected: &[[f32; 4]]) {
    assert_eq!(bits(actual), bits(expected));
}

fn all_finite_alpha(pixels: &[[f32; 4]]) {
    for (index, pixel) in pixels.iter().enumerate() {
        for channel in pixel {
            assert!(channel.is_finite(), "non-finite channel at pixel {index}");
        }
        assert!(
            (0.0..=1.0).contains(&pixel[3]),
            "alpha out of range at pixel {index}: {}",
            pixel[3]
        );
    }
}

#[test]
fn defaults_are_exact_and_new_defaults_match() {
    let default = PixelBurstGrade::default();
    assert_eq!(default.force().to_bits(), 100.0_f64.to_bits());
    assert_eq!(default.gravity().to_bits(), 1.0_f64.to_bits());
    assert_eq!(default.spinning().to_bits(), 360.0_f64.to_bits());
    assert_eq!(default.force_center(), [128.0, 128.0]);
    assert_eq!(
        default.direction_randomness().to_bits(),
        0.099_990_844_726_562_5_f64.to_bits()
    );
    assert_eq!(
        default.speed_randomness().to_bits(),
        0.149_993_896_484_375_f64.to_bits()
    );
    assert_eq!(default.grid_spacing(), 25.0);
    assert_eq!(default.object(), PixelBurstObject::Square);
    assert_eq!(default.object().code(), 2);
    assert_eq!(default.start_time(), 0.0);
    assert_eq!(default.time_seconds(), 0.0);
    assert_eq!(default.frame_rate(), 24.0);
    assert_eq!(default, new_from(Args::default()).unwrap());
    assert_eq!(
        default.direction_randomness(),
        0.0999908447265625,
        "the DB precision must not be divided by 100"
    );
    assert_eq!(default.speed_randomness(), 0.149993896484375);
}

#[test]
fn grade_validation_boundaries_are_structural() {
    assert!(edited(|a| a.force = -10_000.0).is_ok());
    assert!(edited(|a| a.force = 10_000.0).is_ok());
    assert_eq!(
        edited(|a| a.force = -10_000.5).unwrap_err(),
        PixelBurstError::OutOfRange("force")
    );
    assert_eq!(
        edited(|a| a.force = 10_000.5).unwrap_err(),
        PixelBurstError::OutOfRange("force")
    );
    assert_eq!(
        edited(|a| a.force = f64::NAN).unwrap_err(),
        PixelBurstError::NonFinite("force")
    );
    assert_eq!(
        edited(|a| a.force = f64::INFINITY).unwrap_err(),
        PixelBurstError::NonFinite("force")
    );
    assert!(edited(|a| a.gravity = -128.0).is_ok());
    assert!(edited(|a| a.gravity = 128.0).is_ok());
    assert_eq!(
        edited(|a| a.gravity = -128.5).unwrap_err(),
        PixelBurstError::OutOfRange("gravity")
    );
    assert_eq!(
        edited(|a| a.gravity = 128.5).unwrap_err(),
        PixelBurstError::OutOfRange("gravity")
    );
    assert_eq!(
        edited(|a| a.gravity = f64::NEG_INFINITY).unwrap_err(),
        PixelBurstError::NonFinite("gravity")
    );
    assert!(edited(|a| a.spinning = 1.0e300).is_ok());
    assert!(edited(|a| a.spinning = -1.0e300).is_ok());
    assert_eq!(
        edited(|a| a.spinning = f64::NAN).unwrap_err(),
        PixelBurstError::NonFinite("spinning")
    );
    assert!(edited(|a| a.force_center = [-1.0e300, 1.0e300]).is_ok());
    assert_eq!(
        edited(|a| a.force_center = [f64::NAN, 0.0]).unwrap_err(),
        PixelBurstError::NonFinite("force_center")
    );
    assert_eq!(
        edited(|a| a.force_center = [0.0, f64::INFINITY]).unwrap_err(),
        PixelBurstError::NonFinite("force_center")
    );
    assert!(edited(|a| a.direction_randomness = 0.0).is_ok());
    assert!(edited(|a| a.direction_randomness = 1.0).is_ok());
    assert_eq!(
        edited(|a| a.direction_randomness = 1.001).unwrap_err(),
        PixelBurstError::OutOfRange("direction_randomness")
    );
    assert!(edited(|a| a.speed_randomness = 0.0).is_ok());
    assert!(edited(|a| a.speed_randomness = 1.0).is_ok());
    assert_eq!(
        edited(|a| a.speed_randomness = -0.001).unwrap_err(),
        PixelBurstError::OutOfRange("speed_randomness")
    );
    assert!(edited(|a| a.grid_spacing = 1.0).is_ok());
    assert!(edited(|a| a.grid_spacing = 250.0).is_ok());
    assert_eq!(
        edited(|a| a.grid_spacing = 0.999).unwrap_err(),
        PixelBurstError::OutOfRange("grid_spacing")
    );
    assert_eq!(
        edited(|a| a.grid_spacing = 250.001).unwrap_err(),
        PixelBurstError::OutOfRange("grid_spacing")
    );
    for object in 1..=5 {
        assert_eq!(
            edited(|a| a.object = object).unwrap().object().code(),
            object
        );
    }
    assert_eq!(
        edited(|a| a.object = 0).unwrap_err(),
        PixelBurstError::InvalidOption { field: "object", code: 0 }
    );
    assert_eq!(
        edited(|a| a.object = 6).unwrap_err(),
        PixelBurstError::InvalidOption { field: "object", code: 6 }
    );
    assert!(edited(|a| a.start_time = -10_000.0).is_ok());
    assert!(edited(|a| a.start_time = 10_000.0).is_ok());
    assert_eq!(
        edited(|a| a.start_time = 10_000.5).unwrap_err(),
        PixelBurstError::OutOfRange("start_time")
    );
    assert_eq!(
        edited(|a| a.time_seconds = f64::NAN).unwrap_err(),
        PixelBurstError::NonFinite("time_seconds")
    );
    assert_eq!(
        edited(|a| a.frame_rate = 0.0).unwrap_err(),
        PixelBurstError::InvalidFrameRate
    );
    assert_eq!(
        edited(|a| a.frame_rate = -24.0).unwrap_err(),
        PixelBurstError::InvalidFrameRate
    );
    assert_eq!(
        edited(|a| a.frame_rate = f64::NAN).unwrap_err(),
        PixelBurstError::NonFinite("frame_rate")
    );
    assert_eq!(
        edited(|a| a.frame_rate = f64::INFINITY).unwrap_err(),
        PixelBurstError::NonFinite("frame_rate")
    );
    assert!(edited(|a| a.frame_rate = 1.0e-9).is_ok());
    assert!(edited(|a| a.frame_rate = 1.0e9).is_ok());
    let negative_zero = edited(|a| {
        a.force = -0.0;
        a.start_time = -0.0;
        a.force_center = [-0.0, -0.0];
    })
    .unwrap();
    assert_eq!(negative_zero.force().to_bits(), 0.0_f64.to_bits());
    assert_eq!(negative_zero.start_time().to_bits(), 0.0_f64.to_bits());
    assert_eq!(
        negative_zero.force_center().map(f64::to_bits),
        [0.0_f64.to_bits(); 2]
    );
}

#[test]
fn object_codes_and_bilingual_labels_are_complete_and_distinct() {
    assert_eq!(PIXEL_BURST_OBJECT_OPTIONS.len(), 5);
    let mut labels = HashSet::new();
    for (index, option) in PIXEL_BURST_OBJECT_OPTIONS.iter().enumerate() {
        assert_eq!(option.code, index as u8 + 1);
        assert!(!option.zh.trim().is_empty());
        assert!(!option.en.trim().is_empty());
        assert_ne!(option.zh, option.en);
        assert!(labels.insert(option.zh));
        assert!(labels.insert(option.en));
        let object = PixelBurstObject::from_code(option.code).unwrap();
        assert_eq!(object.code(), option.code);
        assert_eq!(object.key(), option.code.to_string());
        assert_eq!(object.option(), option);
        assert_eq!(PixelBurstObject::from_key(object.key()), Some(object));
        assert_eq!(pixel_burst_object_from_key(object.key()), Some(object));
        assert_eq!(object.key().parse::<u8>().unwrap(), option.code);
    }
    assert_eq!(PixelBurstObject::from_code(0), None);
    assert_eq!(PixelBurstObject::from_code(6), None);
    assert_eq!(PixelBurstObject::from_key("0"), None);
    assert_eq!(PixelBurstObject::from_key("6"), None);
    assert_eq!(
        PixelBurstObject::from_key("02"),
        Some(PixelBurstObject::Square)
    );
    assert_eq!(PixelBurstObject::from_key("x"), None);
    assert_eq!(PIXEL_BURST_OBJECT_OPTIONS[0].zh, "矩形片");
    assert_eq!(PIXEL_BURST_OBJECT_OPTIONS[0].en, "Rectangle");
    assert_eq!(PIXEL_BURST_OBJECT_OPTIONS[1].zh, "方形片");
    assert_eq!(PIXEL_BURST_OBJECT_OPTIONS[1].en, "Square");
    assert_eq!(PIXEL_BURST_OBJECT_OPTIONS[2].zh, "三角形");
    assert_eq!(PIXEL_BURST_OBJECT_OPTIONS[2].en, "Triangle");
    assert_eq!(PIXEL_BURST_OBJECT_OPTIONS[3].zh, "菱形");
    assert_eq!(PIXEL_BURST_OBJECT_OPTIONS[3].en, "Diamond");
    assert_eq!(PIXEL_BURST_OBJECT_OPTIONS[4].zh, "圆形");
    assert_eq!(PIXEL_BURST_OBJECT_OPTIONS[4].en, "Circle");
}

#[test]
fn grade_hash_covers_every_authored_field_and_clock() {
    let base = PixelBurstGrade::default();
    let mut standard = DefaultHasher::new();
    base.hash(&mut standard);
    assert_eq!(standard.finish(), hash_of(&base));
    let mutations: &[GradeMutation] = &[
        ("force", Box::new(|g| g.force = 100.5)),
        ("gravity", Box::new(|g| g.gravity = 1.5)),
        ("spinning", Box::new(|g| g.spinning = 360.5)),
        ("center x", Box::new(|g| g.force_center[0] = 128.5)),
        ("center y", Box::new(|g| g.force_center[1] = 128.5)),
        (
            "direction randomness",
            Box::new(|g| g.direction_randomness = 0.2),
        ),
        ("speed randomness", Box::new(|g| g.speed_randomness = 0.2)),
        ("grid spacing", Box::new(|g| g.grid_spacing = 26.0)),
        ("object", Box::new(|g| g.object = PixelBurstObject::Circle)),
        ("start time", Box::new(|g| g.start_time = 0.25)),
        ("time", Box::new(|g| g.time_seconds = 0.125)),
        ("frame rate", Box::new(|g| g.frame_rate = 30.0)),
    ];
    for (name, mutation) in mutations {
        let mut changed = base;
        mutation(&mut changed);
        assert_ne!(hash_of(&base), hash_of(&changed), "{name} collision");
    }
    let mut different = base;
    different.start_time = 1.0;
    let mut different_time = base;
    different_time.start_time = 1.0;
    different_time.time_seconds = 0.5;
    assert_ne!(hash_of(&base), hash_of(&different));
    assert_ne!(
        hash_of(&different),
        hash_of(&different_time),
        "the evaluated clock is part of the signature"
    );
    assert_eq!(hash_of(&base), hash_of(&base));
}

#[test]
fn geometry_bbox_contains_and_area_match_the_five_closed_forms() {
    for spacing in [1.0_f64, 7.5, 25.0, 100.0, 250.0] {
        let half_diagonal = 2.0 * spacing / 5.0;
        let expected = [
            (
                1,
                [-half_diagonal, -spacing / 4.0],
                [half_diagonal, spacing / 4.0],
                0.4,
            ),
            (
                2,
                [-spacing / 2.0, -spacing / 2.0],
                [spacing / 2.0, spacing / 2.0],
                1.0,
            ),
            (
                3,
                [-half_diagonal, -spacing / 3.0],
                [half_diagonal, spacing / 4.0],
                7.0 / 30.0,
            ),
            (
                4,
                [-half_diagonal, -half_diagonal],
                [half_diagonal, half_diagonal],
                0.32,
            ),
            (
                5,
                [-half_diagonal, -half_diagonal],
                [half_diagonal, half_diagonal],
                0.0,
            ),
        ];
        for (code, expected_min, expected_max, relative_area) in expected {
            let object = PixelBurstObject::from_code(code).unwrap();
            let geometry = ShapeGeometry::new(object, spacing);
            for axis in 0..2 {
                close(
                    geometry.bbox_min[axis],
                    expected_min[axis],
                    1e-12,
                    "bbox min",
                );
                close(
                    geometry.bbox_max[axis],
                    expected_max[axis],
                    1e-12,
                    "bbox max",
                );
            }
            // Midpoint Riemann sampling is plenty for the analytic area check.
            let cells = 160;
            let width = geometry.bbox_max[0] - geometry.bbox_min[0];
            let height = geometry.bbox_max[1] - geometry.bbox_min[1];
            let mut hits = 0_u64;
            for a in 0..cells {
                for b in 0..cells {
                    let x = geometry.bbox_min[0] + (a as f64 + 0.5) * width / cells as f64;
                    let y = geometry.bbox_min[1] + (b as f64 + 0.5) * height / cells as f64;
                    if geometry.contains(x, y) {
                        hits += 1;
                    }
                }
            }
            // The sample grid spans the bounding box, so convert its hit
            // fraction back to an absolute area in squared pixels.
            let area_ratio = hits as f64 / (cells * cells) as f64;
            let sampled_area = area_ratio * width * height;
            let analytic = if code == 5 {
                std::f64::consts::PI * 0.16
            } else {
                relative_area
            };
            assert!(
                (sampled_area / (spacing * spacing) - analytic).abs() < 0.01,
                "{object:?} spacing {spacing}: sampled relative area {}, analytic {analytic}",
                sampled_area / (spacing * spacing)
            );
        }
    }
}

#[test]
fn geometry_half_open_boundaries_and_interiors_are_exact() {
    let spacing = 100.0_f64;
    let square = ShapeGeometry::new(PixelBurstObject::Square, spacing);
    assert!(square.contains(0.0, 0.0));
    assert!(square.contains(-50.0, 0.0), "left edge is included");
    assert!(
        !square.contains(50.0, 0.0),
        "right edge belongs to the next cell"
    );
    assert!(square.contains(0.0, -50.0), "top edge is included");
    assert!(
        !square.contains(0.0, 50.0),
        "bottom edge belongs to the next cell"
    );
    assert!(square.contains(49.9, 49.9));
    assert!(!square.contains(50.1, 0.0));
    assert!(!square.contains(0.0, -50.1));
    // Adjacent cells share the edge and only the cell on the right/bottom
    // includes it as its left/top boundary.
    assert!(!square.contains(50.0, 0.0));
    assert!(square.contains(-50.0, 0.0));

    let rectangle = ShapeGeometry::new(PixelBurstObject::Rectangle, spacing);
    assert!(rectangle.contains(39.9, 24.9));
    assert!(!rectangle.contains(40.1, 0.0));
    assert!(!rectangle.contains(0.0, 25.1));
    assert!(rectangle.contains(-40.0, 0.0));
    assert!(!rectangle.contains(40.0, 0.0));
    assert!(rectangle.contains(0.0, -25.0));
    assert!(!rectangle.contains(0.0, 25.0));

    let triangle = ShapeGeometry::new(PixelBurstObject::Triangle, spacing);
    assert!(triangle.contains(0.0, 0.0));
    assert!(triangle.contains(35.0, 20.0));
    assert!(!triangle.contains(-41.0, 24.0));
    assert!(!triangle.contains(41.0, 24.0));
    assert!(!triangle.contains(0.0, -34.0));
    assert!(!triangle.contains(0.0, 26.0));

    let diamond = ShapeGeometry::new(PixelBurstObject::Diamond, spacing);
    assert!(diamond.contains(0.0, 0.0));
    assert!(diamond.contains(39.0, 0.0));
    assert!(!diamond.contains(40.1, 0.0));
    assert!(diamond.contains(0.0, -39.0));
    assert!(!diamond.contains(0.0, -40.1));
    assert!(!diamond.contains(30.0, 30.0));

    let circle = ShapeGeometry::new(PixelBurstObject::Circle, spacing);
    assert!(circle.contains(0.0, 0.0));
    assert!(circle.contains(39.999, 0.0));
    assert!(circle.contains(40.0, 0.0));
    assert!(!circle.contains(40.001, 0.0));
    assert!(circle.contains(0.0, -39.999));
    assert!(!circle.contains(30.0, 30.0));
    assert!(circle.contains(28.0, 28.0));
}

#[test]
fn cell_ranges_partition_all_pixels_including_residual_edges() {
    for spacing in [1.0_f64, 2.5, 7.3, 25.0, 250.0] {
        for (width, height) in [(137_usize, 61_usize), (20, 20), (37, 19), (1, 1)] {
            let columns = (width as f64 / spacing).ceil() as usize;
            for pixel in 0..width {
                let expected = ((pixel as f64 + 0.5) / spacing).floor() as usize;
                let mut owners = 0;
                for i in 0..columns {
                    let (start, end) = cell_pixel_range(i, spacing, width);
                    assert!(start <= end);
                    if start <= pixel && pixel < end {
                        owners += 1;
                        assert_eq!(i, expected, "spacing {spacing} pixel {pixel}");
                    }
                }
                assert_eq!(owners, 1, "spacing {spacing} pixel {pixel}");
            }
            let mut next = 0;
            for i in 0..columns {
                let (start, end) = cell_pixel_range(i, spacing, width);
                assert_eq!(start, next, "spacing {spacing} column gap or overlap");
                next = end;
            }
            assert_eq!(next, width);
            let rows = (height as f64 / spacing).ceil() as usize;
            let mut next = 0;
            for j in 0..rows {
                let (start, end) = cell_pixel_range(j, spacing, height);
                assert_eq!(start, next);
                next = end;
            }
            assert_eq!(next, height);
        }
    }
    assert_eq!(cell_pixel_range(2, 25.0, 64), (50, 64));
    assert_eq!(cell_pixel_range(0, 1.0, 3), (0, 1));
    assert_eq!(cell_pixel_range(3, 1.0, 3), (3, 3));
}

#[test]
fn fixed_hash_vectors_reuse_noise_hash_and_stay_in_open_unit_interval() {
    assert_eq!(
        crate::noise::noise_hash(1, 2, PIXEL_BURST_SALT_DIRECTION),
        0x3F20_B20B
    );
    assert_eq!(
        crate::noise::noise_hash(1, 2, PIXEL_BURST_SALT_SPEED),
        0x3CFF_11BE
    );
    assert_eq!(
        crate::noise::noise_hash(1, 2, PIXEL_BURST_SALT_SPIN),
        0x3762_8417
    );
    assert_eq!(
        crate::noise::noise_hash(1, 2, PIXEL_BURST_SALT_FALLBACK),
        0xA2AC_A4FC
    );
    close(
        random_unit(1, 2, PIXEL_BURST_SALT_DIRECTION),
        0.24659264355432242,
        1e-15,
        "direction vector",
    );
    close(
        random_unit(1, 2, PIXEL_BURST_SALT_SPEED),
        0.2382670488441363,
        1e-15,
        "speed vector",
    );
    close(
        random_unit(1, 2, PIXEL_BURST_SALT_SPIN),
        0.21634698461275548,
        1e-15,
        "spin vector",
    );
    close(
        random_unit(1, 2, PIXEL_BURST_SALT_FALLBACK),
        0.6354468456702307,
        1e-15,
        "fallback vector",
    );
    let mut samples = HashSet::new();
    for j in 0..16_u32 {
        for i in 0..16_u32 {
            for salt in [
                PIXEL_BURST_SALT_DIRECTION,
                PIXEL_BURST_SALT_SPEED,
                PIXEL_BURST_SALT_SPIN,
                PIXEL_BURST_SALT_FALLBACK,
            ] {
                let value = random_unit(i, j, salt);
                assert!(value > 0.0 && value < 1.0);
                samples.insert(crate::noise::noise_hash(i, j, salt));
            }
        }
    }
    assert!(
        samples.len() > 1000,
        "neighbouring tile streams degenerated"
    );
}

fn direction_angle(kinematics: &TileKinematics) -> f64 {
    kinematics.velocity[1].atan2(kinematics.velocity[0])
}

fn wrap_pi(angle: f64) -> f64 {
    (angle + std::f64::consts::PI).rem_euclid(TAU) - std::f64::consts::PI
}

#[test]
fn force_center_chooses_ray_and_force_is_speed_not_acceleration() {
    let unit = grade(|g| {
        g.force = 100.0;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.force_center = [0.0, 0.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 100.0;
    });
    let tile = tile_kinematics(1, 1, &unit, 1.0).unwrap();
    close(tile.center[0], 150.0, 0.0, "tile center x");
    close(tile.center[1], 150.0, 0.0, "tile center y");
    let expected = 100.0 / 2.0_f64.sqrt();
    close(tile.velocity[0], expected, 1e-12, "ray x velocity");
    close(tile.velocity[1], expected, 1e-12, "ray y velocity");
    close(tile.speed_scale, 1.0, 0.0, "no speed randomness");
    assert_eq!(tile.angular_velocity_deg_per_second, 0.0);
    close(tile.position[0], 150.0 + expected, 1e-12, "one second x");
    close(tile.position[1], 150.0 + expected, 1e-12, "one second y");
    close(
        tile.position[0] - tile.center[0],
        tile.velocity[0],
        1e-12,
        "force has no acceleration term",
    );

    let side_center = grade(|g| {
        g.force = 100.0;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.force_center = [0.0, 150.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 100.0;
    });
    let tile = tile_kinematics(1, 1, &side_center, 1.0).unwrap();
    close(tile.velocity[0], 100.0, 1e-12, "horizontal ray x");
    close(tile.velocity[1], 0.0, 1e-12, "horizontal ray y");

    let far_away = tile_kinematics(3, 3, &unit, 2.0).unwrap();
    let near = tile_kinematics(2, 2, &unit, 2.0).unwrap();
    close(
        near.velocity[1].atan2(near.velocity[0]),
        far_away.velocity[1].atan2(far_away.velocity[0]),
        1e-12,
        "ray direction does not depend on distance",
    );
    close(
        far_away.position[0] - far_away.center[0],
        200.0 * far_away.velocity[0] / 100.0,
        1e-9,
        "far tile travels the same speed * tau",
    );
    close(
        far_away.speed_scale,
        1.0,
        0.0,
        "distance does not scale speed",
    );
    close(
        far_away.position[0] - far_away.center[0],
        std::f64::consts::SQRT_2 * 100.0,
        1e-9,
        "center is not an orbit; each tile moves along its own ray",
    );
}

#[test]
fn zero_ray_uses_the_fourth_salt_and_stays_finite() {
    let zero_ray = grade(|g| {
        g.force = 100.0;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.force_center = [50.0, 50.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 100.0;
    });
    let tile = tile_kinematics(0, 0, &zero_ray, 0.5).unwrap();
    let expected = TAU * random_unit(0, 0, PIXEL_BURST_SALT_FALLBACK);
    close(
        direction_angle(&tile),
        expected,
        1e-12,
        "fallback ray angle",
    );
    close(
        tile.velocity[0].hypot(tile.velocity[1]),
        100.0,
        1e-12,
        "speed magnitude",
    );
    assert!(tile.position[0].is_finite() && tile.position[1].is_finite());
    let tile2 = tile_kinematics(0, 0, &zero_ray, 1.5).unwrap();
    close(
        tile2.position[0] - tile2.center[0],
        1.5 * tile.velocity[0],
        1e-12,
        "linear",
    );
    assert!(tile.velocity.iter().all(|v| v.is_finite()));
}

#[test]
fn direction_randomness_bounds_and_full_circle_distribution() {
    let bounded = grade(|g| {
        g.force = 100.0;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.force_center = [0.0, 0.0];
        g.direction_randomness = 0.1;
        g.speed_randomness = 0.0;
        g.grid_spacing = 25.0;
    });
    let mut most_negative = 0.0_f64;
    let mut most_positive = 0.0_f64;
    for j in 0..20_u32 {
        for i in 1..20_u32 {
            let tile = tile_kinematics(i, j, &bounded, 1.0).unwrap();
            let ray = tile.center[1].atan2(tile.center[0]);
            let deviation = wrap_pi(direction_angle(&tile) - ray);
            assert!(deviation.abs() <= 0.1 * std::f64::consts::PI + 1e-12);
            most_negative = most_negative.min(deviation);
            most_positive = most_positive.max(deviation);
        }
    }
    assert!(most_negative < -0.07);
    assert!(most_positive > 0.07);

    let full = grade(|g| {
        g.force = 100.0;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.force_center = [0.0, 0.0];
        g.direction_randomness = 1.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 25.0;
    });
    let mut minimum = 0.0_f64;
    let mut maximum = 0.0_f64;
    for j in 0..60_u32 {
        for i in 1..60_u32 {
            let tile = tile_kinematics(i, j, &full, 1.0).unwrap();
            let ray = tile.center[1].atan2(tile.center[0]);
            let deviation = wrap_pi(direction_angle(&tile) - ray);
            minimum = minimum.min(deviation);
            maximum = maximum.max(deviation);
        }
    }
    assert!(
        minimum < -2.9,
        "direction randomness 1 must reach far backwards"
    );
    assert!(
        maximum > 2.9,
        "direction randomness 1 must reach the other side"
    );

    let radial = grade(|g| {
        g.force = 100.0;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.force_center = [0.0, 0.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 25.0;
    });
    for (i, j) in [(1_u32, 0_u32), (3, 1), (0, 4), (7, 9)] {
        let tile = tile_kinematics(i, j, &radial, 1.0).unwrap();
        let ray = tile.center[1].atan2(tile.center[0]);
        close(
            direction_angle(&tile),
            ray,
            1e-12,
            "zero randomness is radial",
        );
    }
}

#[test]
fn speed_randomness_is_a_scale_multiplier_without_flipping_negative_force() {
    let fixed = grade(|g| {
        g.speed_randomness = 0.0;
        g.direction_randomness = 0.0;
        g.force_center = [0.0, 0.0];
        g.spinning = 0.0;
        g.gravity = 0.0;
    });
    let mut scales = HashSet::new();
    for j in 0..8_u32 {
        for i in 1..8_u32 {
            let tile = tile_kinematics(i, j, &fixed, 1.0).unwrap();
            assert_eq!(tile.speed_scale, 1.0);
            scales.insert(tile.velocity[0].to_bits());
            close(
                direction_angle(&tile),
                tile.center[1].atan2(tile.center[0]),
                1e-12,
                "the unjittered ray angle",
            );
        }
    }
    assert!(scales.len() > 8);

    let full = grade(|g| {
        g.force = 100.0;
        g.speed_randomness = 1.0;
        g.direction_randomness = 0.0;
        g.force_center = [0.0, 0.0];
        g.spinning = 0.0;
        g.gravity = 0.0;
    });
    let mut minimum = 1.0_f64;
    let mut maximum = 0.0_f64;
    for j in 0..20_u32 {
        for i in 1..20_u32 {
            let tile = tile_kinematics(i, j, &full, 1.0).unwrap();
            assert!((0.0..=2.0).contains(&tile.speed_scale));
            close(
                tile.velocity[0].hypot(tile.velocity[1]),
                100.0 * tile.speed_scale,
                1e-9,
                "force * speed scale",
            );
            minimum = minimum.min(tile.speed_scale);
            maximum = maximum.max(tile.speed_scale);
        }
    }
    assert!(minimum < 0.02 && maximum > 1.98);

    let positive = grade(|g| {
        g.force = 100.0;
        g.speed_randomness = 0.5;
        g.direction_randomness = 0.0;
        g.force_center = [0.0, 0.0];
        g.spinning = 0.0;
        g.gravity = 0.0;
    });
    let mut negative = positive;
    negative.force = -100.0;
    for (i, j) in [(1_u32, 0_u32), (2, 3), (5, 1), (7, 7)] {
        let a = tile_kinematics(i, j, &positive, 0.5).unwrap();
        let b = tile_kinematics(i, j, &negative, 0.5).unwrap();
        assert_eq!(a.speed_scale.to_bits(), b.speed_scale.to_bits());
        assert!((0.5..=1.5).contains(&a.speed_scale));
        close(
            b.velocity[0],
            -a.velocity[0],
            1e-12,
            "negative force flips x",
        );
        close(
            b.velocity[1],
            -a.velocity[1],
            1e-12,
            "negative force flips y",
        );
        assert!(b.speed_scale > 0.0);
    }
}

#[test]
fn gravity_uses_signed_y_acceleration_and_nominal_frame_rate() {
    let base = grade(|g| {
        g.force = 100.0;
        g.gravity = 1.0;
        g.spinning = 0.0;
        g.force_center = [0.0, 0.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 100.0;
        g.time_seconds = 0.5;
        g.frame_rate = 24.0;
    });
    let tile = tile_kinematics(1, 1, &base, 0.5).unwrap();
    close(
        tile.position[0],
        tile.center[0] + 0.5 * tile.velocity[0],
        1e-12,
        "x has no gravity",
    );
    close(
        tile.position[1],
        tile.center[1] + 0.5 * tile.velocity[1] + 72.0,
        1e-12,
        "0.5 * gravity * fps^2 * tau^2",
    );
    let doubled = grade(|g| {
        g.force = 100.0;
        g.gravity = 2.0;
        g.spinning = 0.0;
        g.force_center = [0.0, 0.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 100.0;
        g.time_seconds = 0.5;
        g.frame_rate = 24.0;
    });
    let doubled_tile = tile_kinematics(1, 1, &doubled, 0.5).unwrap();
    close(
        doubled_tile.position[1] - tile.center[1],
        tile.position[1] - tile.center[1] + 72.0,
        1e-12,
        "gravity is linear in the displacement",
    );
    let upward = grade(|g| {
        g.force = 100.0;
        g.gravity = -1.0;
        g.spinning = 0.0;
        g.force_center = [0.0, 0.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 100.0;
        g.time_seconds = 0.5;
        g.frame_rate = 24.0;
    });
    let upward_tile = tile_kinematics(1, 1, &upward, 0.5).unwrap();
    close(
        upward_tile.position[1] - tile.center[1],
        tile.position[1] - tile.center[1] - 144.0,
        1e-12,
        "negative gravity points up",
    );
    let linear = grade(|g| {
        g.force = 100.0;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.force_center = [0.0, 0.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 100.0;
        g.time_seconds = 0.5;
        g.frame_rate = 24.0;
    });
    let linear_tile = tile_kinematics(1, 1, &linear, 0.5).unwrap();
    close(
        linear_tile.position[1],
        tile.center[1] + 0.5 * linear_tile.velocity[1],
        1e-12,
        "zero gravity is straight",
    );
    for (fps, rate, displacement) in [
        (24.0_f64, 24.0_f64, 72.0_f64),
        (48.0, 48.0, 288.0),
        (30.0, 30.0, 112.5),
    ] {
        let g = grade(|g| {
            g.force = 100.0;
            g.gravity = 1.0;
            g.spinning = 0.0;
            g.force_center = [0.0, 0.0];
            g.direction_randomness = 0.0;
            g.speed_randomness = 0.0;
            g.grid_spacing = 100.0;
            g.time_seconds = 0.5;
            g.frame_rate = fps;
        });
        let k = tile_kinematics(1, 1, &g, 0.5).unwrap();
        close(
            k.position[1],
            k.center[1] + 0.5 * k.velocity[1] + displacement,
            1e-9,
            "fps enters gravity as F^2",
        );
        assert_eq!(g.frame_rate().to_bits(), rate.to_bits());
    }
}

#[test]
fn spinning_is_random_signed_degrees_per_second_and_mirrors_with_the_parameter() {
    let off = grade(|g| {
        g.force = 0.0;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.force_center = [250.0, 250.0];
        g.grid_spacing = 25.0;
    });
    for (i, j) in [(1_u32, 0_u32), (0, 1), (4, 5)] {
        let k = tile_kinematics(i, j, &off, 3.0).unwrap();
        assert_eq!(k.cos_phi, 1.0);
        assert_eq!(k.sin_phi, 0.0);
        assert_eq!(k.position, k.center);
        assert_eq!(k.velocity, [0.0, 0.0]);
    }

    let on = grade(|g| {
        g.force = 0.0;
        g.gravity = 0.0;
        g.spinning = 360.0;
        g.force_center = [250.0, 250.0];
        g.grid_spacing = 25.0;
    });
    let mut sign_positive = false;
    let mut sign_negative = false;
    for j in 0..12_u32 {
        for i in 0..12_u32 {
            let k = tile_kinematics(i, j, &on, 0.25).unwrap();
            let expected_omega = 360.0 * (2.0 * random_unit(i, j, PIXEL_BURST_SALT_SPIN) - 1.0);
            close(
                k.angular_velocity_deg_per_second,
                expected_omega,
                1e-12,
                "random spin",
            );
            let expected_phi = (expected_omega * 0.25).rem_euclid(360.0).to_radians();
            close(k.cos_phi, expected_phi.cos(), 1e-12, "cos(omega*tau)");
            close(k.sin_phi, expected_phi.sin(), 1e-12, "sin(omega*tau)");
            sign_positive |= expected_omega > 1.0;
            sign_negative |= expected_omega < -1.0;
            assert_eq!(k.position, k.center, "rotation axis stays at cell center");
        }
    }
    assert!(
        sign_positive && sign_negative,
        "default spinning mixes both signs"
    );
    let mirrored = grade(|g| {
        g.force = 0.0;
        g.gravity = 0.0;
        g.spinning = -360.0;
        g.force_center = [250.0, 250.0];
        g.grid_spacing = 25.0;
    });
    let a = tile_kinematics(3, 4, &on, 0.25).unwrap();
    let b = tile_kinematics(3, 4, &mirrored, 0.25).unwrap();
    close(
        b.angular_velocity_deg_per_second,
        -a.angular_velocity_deg_per_second,
        1e-12,
        "negative spinning mirrors the angle",
    );
    close(b.cos_phi, a.cos_phi, 1e-12, "mirrored cosine");
    close(b.sin_phi, -a.sin_phi, 1e-12, "mirrored sine");
    let identity = tile_kinematics(3, 4, &on, 0.0).unwrap();
    assert_eq!((identity.cos_phi, identity.sin_phi), (1.0, 0.0));
    assert_eq!(identity.position, identity.center);
}

#[test]
fn huge_spinning_is_reduced_before_trig_and_cannot_overflow_the_kernel() {
    let huge = grade(|g| {
        g.force = 10_000.0;
        g.gravity = 128.0;
        g.spinning = 1.0e300;
        g.force_center = [128.0, 128.0];
        g.direction_randomness = 1.0;
        g.speed_randomness = 1.0;
        g.grid_spacing = 25.0;
        g.time_seconds = 1.0e6;
    });
    for (i, j) in [(0_u32, 0_u32), (1, 2), (5, 4)] {
        let k = tile_kinematics(i, j, &huge, 1.0e6).unwrap();
        assert!(k.cos_phi.is_finite() && k.sin_phi.is_finite());
        assert!(k.cos_phi.abs() <= 1.0 && k.sin_phi.abs() <= 1.0);
        assert!(k.position.iter().all(|v| v.is_finite()));
    }
    // Reduction makes the angular term finite; a displacement that overflows
    // is skipped instead of producing NaN.
    assert!(tile_kinematics(0, 0, &huge, f64::MAX).is_none());

    let input = patterned(12, 9);
    let mut extreme = grade(|g| {
        g.force = 10_000.0;
        g.gravity = 128.0;
        g.spinning = 1.0e300;
        g.force_center = [1.0e300, -1.0e300];
        g.direction_randomness = 1.0;
        g.speed_randomness = 1.0;
        g.grid_spacing = 1.0;
        g.time_seconds = 1.0e300;
        g.start_time = -10_000.0;
    });
    let original = input.clone();
    let (output, _) = render(&input, 12, 9, &extreme);
    assert_eq!(input, original, "input must not mutate");
    all_finite_alpha(&output);
    extreme.time_seconds = 0.0;
    extreme.start_time = 0.0;
    extreme.spinning = 1.0e300;
    let (output, _) = render(&input, 12, 9, &extreme);
    all_finite_alpha(&output);
}

#[test]
fn object_only_changes_geometry_not_kinematics_or_random_streams() {
    let base = grade(|g| {
        g.force = 100.0;
        g.gravity = 1.0;
        g.spinning = 360.0;
        g.force_center = [0.0, 0.0];
        g.direction_randomness = 0.4;
        g.speed_randomness = 0.6;
        g.grid_spacing = 40.0;
    });
    let reference = tile_kinematics(2, 3, &base, 0.7).unwrap();
    for object in [
        PixelBurstObject::Rectangle,
        PixelBurstObject::Square,
        PixelBurstObject::Triangle,
        PixelBurstObject::Diamond,
        PixelBurstObject::Circle,
    ] {
        let mut changed = base;
        changed.object = object;
        let k = tile_kinematics(2, 3, &changed, 0.7).unwrap();
        assert_eq!(k.center, reference.center);
        assert_eq!(k.position, reference.position);
        assert_eq!(k.velocity, reference.velocity);
        assert_eq!(k.speed_scale, reference.speed_scale);
        assert_eq!(
            k.angular_velocity_deg_per_second,
            reference.angular_velocity_deg_per_second
        );
        assert_eq!(k.cos_phi, reference.cos_phi);
        assert_eq!(k.sin_phi, reference.sin_phi);
    }
    let mut other_force = base;
    other_force.force = -40.0;
    other_force.object = PixelBurstObject::Circle;
    let k = tile_kinematics(2, 3, &other_force, 0.7).unwrap();
    assert_eq!(k.speed_scale.to_bits(), reference.speed_scale.to_bits());
    assert_eq!(
        k.angular_velocity_deg_per_second.to_bits(),
        reference.angular_velocity_deg_per_second.to_bits()
    );
    close(
        direction_angle(&k),
        wrap_pi(direction_angle(&reference) + std::f64::consts::PI),
        1e-12,
        "negative force reverses the ray angle",
    );
}

#[test]
fn time_before_start_is_an_exact_byte_pass_through_without_mutation() {
    let mut input = patterned(13, 7);
    // Include hidden RGB under zero alpha, negative alpha, HDR RGB and tiny alpha.
    input[0] = [5.5, -2.25, 1.0e20, 0.0];
    input[1] = [1.0, 2.0, 3.0, 1.0e-30];
    input[2] = [7.0, -8.0, 1.0e10, 0.5];
    let original = input.clone();
    let waiting = grade(|g| {
        g.time_seconds = 1.0;
        g.start_time = 2.0;
    });
    let mut output = vec![[99.0_f32; 4]; input.len()];
    let changed = pixel_burst_frame_f32(&input, &mut output, 13, 7, &waiting).unwrap();
    assert!(!changed);
    assert_bits_eq(&output, &original);
    assert_eq!(input, original, "input must not mutate");
    // Exact start time is already started, not a pass-through.
    let started = grade(|g| {
        g.time_seconds = 2.0;
        g.start_time = 2.0;
    });
    let (at_start, changed) = render(&input, 13, 7, &started);
    assert!(changed);
    assert_ne!(bits(&at_start), bits(&original));
    // A negative start is not clamped to zero: at owner time 0 the clip is
    // already exploded by one second.
    let negative_start = grade(|g| {
        g.time_seconds = 0.0;
        g.start_time = -1.0;
    });
    let (negative_output, changed) = render(&input, 13, 7, &negative_start);
    assert!(changed);
    let mut expected_equiv = negative_start;
    expected_equiv.start_time = 0.0;
    expected_equiv.time_seconds = 1.0;
    let (equiv_output, _) = render(&input, 13, 7, &expected_equiv);
    assert_bits_eq(&negative_output, &equiv_output);
    // Moving start alone with absolute time fixed only changes tau.
    let later_start = grade(|g| {
        g.time_seconds = 0.0;
        g.start_time = -0.25;
    });
    let mut same_tau = later_start;
    same_tau.start_time = 0.0;
    same_tau.time_seconds = 0.25;
    let (a, _) = render(&input, 13, 7, &later_start);
    let (b, _) = render(&input, 13, 7, &same_tau);
    assert_bits_eq(&a, &b);
}

#[test]
fn kernel_rejects_bad_buffers_and_oversized_extents_structurally() {
    let input = uniform(4, 4, [0.2, 0.3, 0.4, 1.0]);
    let mut short_output = vec![[0.0_f32; 4]; 15];
    assert_eq!(
        pixel_burst_frame_f32(&input, &mut short_output, 4, 4, &PixelBurstGrade::default())
            .unwrap_err(),
        PixelBurstError::InvalidPixelBuffer
    );
    assert_eq!(
        pixel_burst_frame_f32(
            &input[..15],
            &mut input[..0].to_vec(),
            4,
            4,
            &PixelBurstGrade::default()
        )
        .unwrap_err(),
        PixelBurstError::InvalidPixelBuffer
    );
    let empty: Vec<[f32; 4]> = Vec::new();
    let mut empty_output: Vec<[f32; 4]> = Vec::new();
    assert_eq!(
        pixel_burst_frame_f32(
            &empty,
            &mut empty_output,
            65_536,
            65_536,
            &PixelBurstGrade::default()
        )
        .unwrap_err(),
        PixelBurstError::ExtentOverflow
    );
    // Empty frames are valid and publish nothing.
    assert!(
        !pixel_burst_frame_f32(&empty, &mut empty_output, 0, 5, &PixelBurstGrade::default())
            .unwrap()
    );
    assert!(empty_output.is_empty());
}

#[test]
fn default_square_at_tau_zero_covers_the_whole_frame_and_hits_without_holes() {
    let color = [0.2_f32, 0.4, 0.6, 1.0];
    for (width, height) in [(64_usize, 48_usize), (37, 19), (25, 25), (5, 7), (1, 1)] {
        let input = uniform(width, height, color);
        let g = PixelBurstGrade::default();
        let (output, _) = render(&input, width, height, &g);
        all_finite_alpha(&output);
        for (index, pixel) in output.iter().enumerate() {
            assert!(
                pixel[3] >= 0.999,
                "hole at pixel {index} on {width}x{height}: alpha {}",
                pixel[3]
            );
            for channel in 0..3 {
                close(
                    f64::from(pixel[channel]),
                    f64::from(color[channel]),
                    2e-6,
                    "uniform color at tau zero",
                );
            }
        }
    }
}

#[test]
fn all_five_shapes_rasterize_with_their_analytic_areas_at_tau_zero() {
    let width = 20_usize;
    let height = 20_usize;
    let spacing = 20.0_f64;
    let input = uniform(width, height, [0.3, 0.5, 0.7, 1.0]);
    let expected_ratios = [
        (PixelBurstObject::Rectangle, 0.4_f64),
        (PixelBurstObject::Square, 1.0),
        (PixelBurstObject::Triangle, 7.0 / 30.0),
        (PixelBurstObject::Diamond, 0.32),
        (PixelBurstObject::Circle, std::f64::consts::PI * 0.16),
    ];
    for (object, expected_ratio) in expected_ratios {
        let g = grade(|g| {
            g.grid_spacing = spacing;
            g.object = object;
            g.time_seconds = 0.0;
        });
        let (output, _) = render(&input, width, height, &g);
        all_finite_alpha(&output);
        let sum_alpha: f64 = output.iter().map(|pixel| f64::from(pixel[3])).sum();
        let measured = sum_alpha / (width * height) as f64;
        assert!(
            (measured - expected_ratio).abs() < 0.012,
            "{object:?}: measured coverage {measured}, expected {expected_ratio}"
        );
        let transparent = output.iter().filter(|p| p[3] < 1.0 / 1024.0).count();
        if object == PixelBurstObject::Square {
            assert_eq!(transparent, 0);
        } else {
            assert!(
                transparent > 20,
                "{object:?} should expose transparent negative space"
            );
        }
        for pixel in &output {
            if pixel[3] > 0.01 {
                for channel in 0..3 {
                    close(
                        f64::from(pixel[channel]),
                        f64::from(input[0][channel]),
                        2e-6,
                        "shape changes coverage, never color",
                    );
                }
            } else {
                assert_eq!(*pixel, [0.0; 4], "transparent output is canonical zero");
            }
            assert!((0.0..=1.0).contains(&pixel[3]));
        }
    }
}

#[test]
fn spacing_is_absolute_pixels_and_residual_cells_change_the_grid_identity() {
    let width = 37_usize;
    let height = 19_usize;
    let color = [0.15_f32, 0.35, 0.55, 1.0];
    let input = uniform(width, height, color);
    for spacing in [1.0_f64, 25.0, 37.0, 250.0] {
        let g = grade(|g| {
            g.grid_spacing = spacing;
            g.time_seconds = 0.0;
        });
        let (output, _) = render(&input, width, height, &g);
        all_finite_alpha(&output);
        for pixel in &output {
            assert!(pixel[3] >= 0.999, "spacing {spacing}: hole at tau zero");
            for channel in 0..3 {
                close(
                    f64::from(pixel[channel]),
                    f64::from(color[channel]),
                    2e-6,
                    "square tiles fill the frame at any spacing",
                );
            }
        }
    }
    // Fractional spacing cannot cover a destination pixel exactly once at
    // tau zero: partial tiles source-over, which is allowed to reduce alpha.
    let fractional = grade(|g| {
        g.grid_spacing = 7.3;
        g.time_seconds = 0.0;
    });
    let (output, _) = render(&input, width, height, &fractional);
    all_finite_alpha(&output);
    assert!(output.iter().any(|pixel| pixel[3] < 0.99));
    assert!(output.iter().any(|pixel| pixel[3] > 0.99));

    // Changing spacing changes the number of independently moving particles.
    let s1 = grade(|g| {
        g.grid_spacing = 5.3;
        g.time_seconds = 0.0;
    });
    let s2 = grade(|g| {
        g.grid_spacing = 11.3;
        g.time_seconds = 0.0;
    });
    let patterned_input = patterned(width, height);
    let (a, _) = render(&patterned_input, width, height, &s1);
    let (b, _) = render(&patterned_input, width, height, &s2);
    assert_ne!(bits(&a), bits(&b));
}

#[test]
fn rotation_is_clockwise_about_each_cell_center_without_moving_other_pixels() {
    let mut g = grade(|g| {
        g.force = 0.0;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.force_center = [10.0, 10.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 20.0;
        g.time_seconds = 1.0;
        g.start_time = 0.0;
        g.frame_rate = 24.0;
    });
    let sign = 2.0 * random_unit(0, 0, PIXEL_BURST_SALT_SPIN) - 1.0;
    g.spinning = 90.0 / sign;
    let k = tile_kinematics(0, 0, &g, 1.0).unwrap();
    close(k.cos_phi, 0.0, 1e-12, "quarter-turn cosine");
    close(k.sin_phi, 1.0, 1e-12, "quarter-turn sine");
    assert_eq!(k.position, k.center, "spinning does not translate");
    let mut input = uniform(20, 20, [0.0, 0.0, 1.0, 1.0]);
    for y in 0..20 {
        for x in 0..10 {
            input[y * 20 + x] = [1.0, 0.0, 0.0, 1.0];
        }
    }
    let (output, _) = render(&input, 20, 20, &g);
    all_finite_alpha(&output);
    for y in [2_usize, 5, 7] {
        for x in [3_usize, 10, 16] {
            let top = output[y * 20 + x];
            assert!(
                top[0] > 0.95 && top[2] < 0.05,
                "left half rotates to top: {top:?}"
            );
            assert!(top[3] > 0.95);
        }
    }
    for y in [12_usize, 15, 17] {
        for x in [3_usize, 10, 16] {
            let bottom = output[y * 20 + x];
            assert!(
                bottom[2] > 0.95 && bottom[0] < 0.05,
                "right half rotates to bottom: {bottom:?}"
            );
            assert!(bottom[3] > 0.95);
        }
    }
    // The rotation axis is the unclipped cell center. Rotating an edge cell
    // clipped by the source frame must not shift the axis to a centroid.
    let edge = grade(|g| {
        g.force = 0.0;
        g.gravity = 0.0;
        g.spinning = 90.0;
        g.force_center = [128.0, 128.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 20.0;
        g.object = PixelBurstObject::Rectangle;
        g.time_seconds = 0.0;
    });
    let mut edge_grade = edge;
    let edge_sign = 2.0 * random_unit(10, 0, PIXEL_BURST_SALT_SPIN) - 1.0;
    edge_grade.time_seconds = 1.0;
    edge_grade.spinning = 90.0 / edge_sign;
    let width = 3_usize;
    let edge_input = uniform(width, 20, [1.0, 1.0, 1.0, 1.0]);
    let (edge_output, _) = render(&edge_input, width, 20, &edge_grade);
    all_finite_alpha(&edge_output);
}

#[test]
fn tile_bilinear_sampling_clamps_to_its_own_pixel_rectangle() {
    let input = [
        [1.0_f32, 0.0, 0.0, 0.5],
        [1.0, 0.0, 0.0, 0.5],
        [0.0, 0.0, 1.0, 0.5],
        [0.0, 0.0, 1.0, 0.5],
    ];
    for ux in [0.1_f64, 0.5, 1.0, 1.5, 1.99, 2.5] {
        let sample = sample_tile_bilinear(&input, 4, 0, 2, 0, 1, ux, 0.5).unwrap();
        close(sample[0], 0.5, 1e-12, "red is clamped inside tile zero");
        close(sample[2], 0.0, 1e-12, "blue never leaks into tile zero");
        close(sample[3], 0.5, 1e-12, "alpha is premultiplied consistently");
    }
    for ux in [2.0_f64, 2.5, 3.0, 3.9] {
        let sample = sample_tile_bilinear(&input, 4, 2, 4, 0, 1, ux, 0.5).unwrap();
        close(sample[2], 0.5, 1e-12, "blue stays inside tile one");
        close(sample[0], 0.0, 1e-12, "red never leaks into tile one");
    }
    assert!(sample_tile_bilinear(&input, 4, 0, 2, 0, 1, f64::NAN, 0.5).is_none());
    assert!(sample_tile_bilinear(&input, 4, 2, 2, 0, 1, 1.0, 0.5).is_none());

    // End-to-end half-transparent red/blue neighbors at tau zero. A global
    // bilinear sampler would mix blue into pixel 1 of the red tile.
    let frame = [
        [1.0_f32, 0.0, 0.0, 0.5],
        [1.0, 0.0, 0.0, 0.5],
        [0.0, 0.0, 1.0, 0.5],
        [0.0, 0.0, 1.0, 0.5],
    ];
    let g = grade(|g| {
        g.grid_spacing = 2.0;
        g.time_seconds = 0.0;
        g.object = PixelBurstObject::Square;
    });
    let (output, _) = render(&frame, 4, 1, &g);
    all_finite_alpha(&output);
    for pixel in &output[..2] {
        close(f64::from(pixel[0]), 1.0, 2e-6, "left pixel stays red");
        close(
            f64::from(pixel[2]),
            0.0,
            2e-6,
            "left pixel has no blue leak",
        );
        close(f64::from(pixel[3]), 0.5, 2e-6, "left alpha");
    }
    for pixel in &output[2..] {
        close(f64::from(pixel[2]), 1.0, 2e-6, "right pixel stays blue");
        close(
            f64::from(pixel[0]),
            0.0,
            2e-6,
            "right pixel has no red leak",
        );
        close(f64::from(pixel[3]), 0.5, 2e-6, "right alpha");
    }
}

#[test]
fn semi_transparent_premultiplied_composition_preserves_hdr_and_tiny_alpha() {
    let g = grade(|g| {
        g.grid_spacing = 250.0;
        g.time_seconds = 0.0;
    });
    for pixel in [
        [2.0_f32, 0.5, 0.25, 0.5],
        [8.0, 4.0, 0.0, 0.5],
        [2.0, 2.0, 3.0, 1.0e-30],
        [1.0, 2.0, 3.0, 1.0e-7],
    ] {
        let (output, _) = render(&[pixel], 1, 1, &g);
        all_finite_alpha(&output);
        let out = output[0];
        assert!(
            f64::from(out[3]) > 0.0,
            "low alpha must not hit an epsilon threshold"
        );
        for channel in 0..3 {
            let relative = (f64::from(out[channel]) - f64::from(pixel[channel])).abs()
                / f64::from(pixel[channel]).abs().max(1.0);
            assert!(
                relative < 2e-6,
                "straight channel {channel}: {} vs {} (alpha {out:?})",
                out[channel],
                pixel[channel]
            );
        }
    }
    let hdr = render(&[[8.0_f32, 4.0, 0.25, 0.5]], 1, 1, &g).0[0];
    assert!(
        hdr[0] > 1.0 && hdr[1] > 1.0,
        "HDR RGB must not be clamped to one"
    );
    // Inputs are straight alpha: alpha above one clamps to one, and a zero or
    // negative alpha contributes no hidden color.
    let clamped = render(&[[0.5_f32, 0.5, 0.5, 2.0]], 1, 1, &g).0[0];
    close(f64::from(clamped[3]), 1.0, 1e-7, "alpha clamped to one");
    close(
        f64::from(clamped[0]),
        0.5,
        2e-6,
        "straight color alpha-clamped",
    );
    let hidden = render(&[[5.0_f32, 6.0, 7.0, 0.0]], 1, 1, &g).0[0];
    assert_eq!(hidden, [0.0; 4]);
    let negative = render(&[[5.0_f32, 6.0, 7.0, -1.0]], 1, 1, &g).0[0];
    assert_eq!(negative, [0.0; 4]);
    assert_eq!(premultiplied_f64([5.0, 6.0, 7.0, 0.0]), Some([0.0; 4]));
    assert_eq!(premultiplied_f64([5.0, 6.0, 7.0, -0.5]), Some([0.0; 4]));
    assert_eq!(premultiplied_f64([5.0, 6.0, 7.0, f32::NAN]), None);
    assert_eq!(premultiplied_f64([f32::NAN, 6.0, 7.0, 0.5]), None);
    assert_eq!(
        premultiplied_f64([0.5, 0.5, 0.5, 2.0]),
        Some([0.5, 0.5, 0.5, 1.0])
    );
}

#[test]
fn a_ballistic_tile_can_leave_the_frame_and_re_enter_without_history() {
    let width = 32_usize;
    let height = 32_usize;
    let color = [0.25_f32, 0.5, 0.75, 1.0];
    let input = uniform(width, height, color);
    let mut g = grade(|g| {
        g.force = 5000.0;
        g.gravity = 1.0;
        g.spinning = 0.0;
        g.force_center = [16.0, 1000.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 32.0;
        g.time_seconds = 0.1;
        g.frame_rate = 24.0;
    });
    // Upward launch from the center, pulled down by gravity F^2.
    let (outside, _) = render(&input, width, height, &g);
    all_finite_alpha(&outside);
    assert!(outside.iter().all(|pixel| pixel[3] == 0.0));
    let return_time = 2.0 * 5000.0 / (1.0 * 24.0 * 24.0);
    g.time_seconds = return_time;
    let (returned, _) = render(&input, width, height, &g);
    all_finite_alpha(&returned);
    let alpha_sum: f64 = returned.iter().map(|pixel| f64::from(pixel[3])).sum();
    assert!(
        alpha_sum > 0.95 * (width * height) as f64,
        "the tile re-enters the frame"
    );
    for pixel in &returned {
        if pixel[3] > 0.01 {
            close(
                f64::from(pixel[0]),
                f64::from(color[0]),
                2e-5,
                "re-entry color",
            );
        }
    }
    // Rendering the return time alone after the outside time is pure closed form.
    let fresh = render(&input, width, height, &g).0;
    assert_bits_eq(&returned, &fresh);
}

#[test]
fn same_frame_replays_bit_exactly_after_future_and_reverse_playback() {
    let width = 24_usize;
    let height = 17_usize;
    let input = patterned(width, height);
    let at = |time: f64| grade(|g| g.time_seconds = time);
    let (baseline, _) = render(&input, width, height, &at(0.7));
    let (again, _) = render(&input, width, height, &at(0.7));
    assert_bits_eq(&baseline, &again);
    // Jump into the future, reverse, skip, then replay the same frame.
    for time in [3.0, 2.5, 0.0, 100.0, 0.05, 0.7] {
        let (other, _) = render(&input, width, height, &at(time));
        all_finite_alpha(&other);
    }
    let (replayed, _) = render(&input, width, height, &at(0.7));
    assert_bits_eq(&baseline, &replayed);
    // Sequential 0..N evaluations equal evaluating N alone.
    let mut sequence = Vec::new();
    for step in 1..=12_u32 {
        let g = at(f64::from(step) * 0.0625);
        let (out, _) = render(&input, width, height, &g);
        if step == 12 {
            sequence = out;
        }
    }
    let direct = render(&input, width, height, &at(12.0 * 0.0625)).0;
    assert_bits_eq(&sequence, &direct);
    // Shift start and absolute time together: only tau remains in the frame.
    let shifted = grade(|g| {
        g.start_time = -0.3;
        g.time_seconds = 0.4;
    });
    let unshifted = grade(|g| {
        g.start_time = 0.0;
        g.time_seconds = 0.7;
    });
    assert_bits_eq(
        &render(&input, width, height, &shifted).0,
        &render(&input, width, height, &unshifted).0,
    );
    // The randomness does not redraw with time: only tau-dependent fields move.
    let early = tile_kinematics(1, 2, &grade(|g| g.time_seconds = 0.1), 0.1).unwrap();
    let late = tile_kinematics(1, 2, &grade(|g| g.time_seconds = 5.0), 5.0).unwrap();
    assert_eq!(early.speed_scale, late.speed_scale);
    assert_eq!(
        early.angular_velocity_deg_per_second,
        late.angular_velocity_deg_per_second
    );
    close(
        early.velocity[1].atan2(early.velocity[0]),
        late.velocity[1].atan2(late.velocity[0]),
        1e-15,
        "direction does not redraw per frame",
    );
}

#[test]
fn cancellation_is_atomic_at_tile_and_row_checkpoints() {
    let width = 23_usize;
    let height = 17_usize;
    let input = patterned(width, height);
    let g = grade(|g| g.time_seconds = 0.4);
    let expected = render(&input, width, height, &g).0;
    let mut total_calls = 0_usize;
    let mut probe = input.clone();
    apply_pixel_burst_f32_controlled(&mut probe, width, height, &g, &mut || {
        total_calls += 1;
        Ok::<(), ()>(())
    })
    .unwrap();
    assert!(total_calls > 20);
    for fail_at in [1_usize, 2, 5, 20, total_calls] {
        let mut pixels = input.clone();
        let mut calls = 0_usize;
        let result = apply_pixel_burst_f32_controlled(&mut pixels, width, height, &g, &mut || {
            calls += 1;
            if calls == fail_at {
                Err(calls)
            } else {
                Ok(())
            }
        });
        match result {
            Err(PixelBurstControlledError::Checkpoint(value)) => assert_eq!(value, fail_at),
            other => panic!("expected cancellation at {fail_at}, got {other:?}"),
        }
        assert_eq!(
            pixels, input,
            "cancellation must not publish a partial frame"
        );
    }
    let mut pixels = input.clone();
    let mut calls = 0_usize;
    let changed = apply_pixel_burst_f32_controlled(&mut pixels, width, height, &g, &mut || {
        calls += 1;
        Ok::<(), ()>(())
    })
    .unwrap();
    assert!(
        calls > 20,
        "checkpoints ran at tile/pixel-row/last-row boundaries"
    );
    assert!(changed);
    assert_bits_eq(&pixels, &expected);
    // Invalid buffer is a structured domain error, not a checkpoint error.
    let mut short = vec![[0.0_f32; 4]; 3];
    let result = apply_pixel_burst_f32_controlled(&mut short, 2, 2, &g, &mut || Ok::<(), ()>(()));
    assert!(matches!(
        result,
        Err(PixelBurstControlledError::PixelBurst(
            PixelBurstError::InvalidPixelBuffer
        ))
    ));
    assert_eq!(short, vec![[0.0_f32; 4]; 3]);
}

#[test]
fn invalid_intermediate_inputs_never_escape_as_non_finite_output() {
    // A tile whose f64 closed form overflows is skipped, not written as NaN.
    let g = grade(|g| {
        g.force = 10_000.0;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.force_center = [0.0, 0.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.grid_spacing = 25.0;
        g.time_seconds = f64::MAX;
    });
    let input = patterned(8, 8);
    let (output, _) = render(&input, 8, 8, &g);
    all_finite_alpha(&output);
    // NaN/Inf source samples are skipped rather than poisoning the destination.
    let mut bad = uniform(8, 8, [0.2, 0.3, 0.4, 0.5]);
    bad[10] = [f32::NAN, 1.0, 1.0, 1.0];
    bad[20] = [1.0, f32::INFINITY, 1.0, 1.0];
    let g = grade(|g| g.time_seconds = 0.2);
    let (output, _) = render(&bad, 8, 8, &g);
    all_finite_alpha(&output);
    for pixel in &input {
        assert!(pixel.iter().all(|channel| channel.is_finite()));
    }
}

#[test]
fn a_subpixel_displacement_is_visible_and_does_not_quantize_tau() {
    let width = 12_usize;
    let height = 9_usize;
    let input = patterned(width, height);
    let g = grade(|g| {
        g.force = 0.0001;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.force_center = [0.0, 0.0];
        g.direction_randomness = 0.0;
        g.speed_randomness = 0.0;
        g.time_seconds = 1.0;
    });
    let (moved, changed) = render(&input, width, height, &g);
    assert!(changed, "subpixel bilinear motion must change the frame");
    all_finite_alpha(&moved);
    let stationary = grade(|g| {
        g.force = 0.0;
        g.gravity = 0.0;
        g.spinning = 0.0;
        g.time_seconds = 1.0;
    });
    let (still, _) = render(&input, width, height, &stationary);
    assert_ne!(bits(&moved), bits(&still));
}

#[test]
fn source_geometry_is_clipped_to_the_actual_frame_before_motion() {
    let width = 20_usize;
    let height = 20_usize;
    let color = [0.4_f32, 0.6, 0.8, 1.0];
    let input = uniform(width, height, color);
    // One 25 px cell anchored at (0,0) extends past the 20x20 source frame.
    // A square must only own [0, 20), not sample its clamped border beyond it.
    let g = grade(|g| {
        g.grid_spacing = 25.0;
        g.time_seconds = 0.0;
    });
    let (output, _) = render(&input, width, height, &g);
    all_finite_alpha(&output);
    for pixel in &output {
        assert!(
            pixel[3] >= 0.999,
            "clipped square still fills the real frame"
        );
    }
    let rect = grade(|g| {
        g.grid_spacing = 25.0;
        g.object = PixelBurstObject::Rectangle;
        g.time_seconds = 0.0;
    });
    let (output, _) = render(&input, width, height, &rect);
    all_finite_alpha(&output);
    // rectangle is x in [2.5, 22.5] intersected with [0,20) and
    // y in [6.25, 18.75]; only that intersection may be referenced.
    for y in 0..height {
        for x in 0..width {
            let alpha = output[y * width + x][3];
            // The cutoff is geometric and coverage is multisampled; allow
            // pixels those edges touch at a subsample, but no others.
            let expected_x = (2..=19).contains(&x);
            let expected_y = (6..=18).contains(&y);
            if !expected_x || !expected_y {
                assert_eq!(alpha, 0.0, "outside clipped rectangle at ({x},{y})");
            }
        }
    }
    assert!(output[8 * width + 4][3] > 0.99);
    assert!(output[8 * width + 3][3] > 0.99);
    assert!(output[8 * width + 2][3] > 0.0);
    assert_eq!(output[8 * width + 1], [0.0; 4]);
    assert_eq!(output[2 * width + 5], [0.0; 4]);
}

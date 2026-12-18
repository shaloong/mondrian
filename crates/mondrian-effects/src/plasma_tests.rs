//! Unit and graph tests for the clean-room GEN-05 Plasma generator.
//!
//! The oracle below is this project's v1 contract, not a host screenshot.
//! Trigonometry and field accumulation stay in f64 and round to f32 once.

use super::*;
use mondrian_core::automation::PropertyMutation;
use mondrian_core::types::WorkingColorSpace;
use mondrian_core::{ColorFrameAlpha, ImageSampling, PropertyHost, PropertyValue, TimelineTime};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy)]
struct Spec {
    alpha_phase: f64,
    phase: f64,
    red_phase: f64,
    green_phase: f64,
    blue_phase: f64,
    circle_1_center: [f64; 3],
    circle_1: f64,
    circle_1_scale: f64,
    circle_1_type: u8,
    circle_2_center: [f64; 3],
    circle_2: f64,
    circle_2_scale: f64,
    circle_2_type: u8,
    circle_3_center: [f64; 3],
    circle_3: f64,
    circle_3_scale: f64,
    circle_3_type: u8,
    circle_4_center: [f64; 3],
    circle_4: f64,
    circle_4_scale: f64,
    circle_4_type: u8,
    scale: f64,
    depth: i64,
    operation: u8,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            alpha_phase: PLASMA_DEFAULT_ALPHA_PHASE,
            phase: PLASMA_DEFAULT_PHASE,
            red_phase: PLASMA_DEFAULT_RED_PHASE,
            green_phase: PLASMA_DEFAULT_GREEN_PHASE,
            blue_phase: PLASMA_DEFAULT_BLUE_PHASE,
            circle_1_center: PLASMA_DEFAULT_CIRCLE_1_CENTER,
            circle_1: PLASMA_DEFAULT_CIRCLE_WEIGHT,
            circle_1_scale: PLASMA_DEFAULT_CIRCLE_SCALE,
            circle_1_type: PLASMA_DEFAULT_CIRCLE_1_TYPE,
            circle_2_center: PLASMA_DEFAULT_CIRCLE_2_CENTER,
            circle_2: PLASMA_DEFAULT_CIRCLE_WEIGHT,
            circle_2_scale: PLASMA_DEFAULT_CIRCLE_SCALE,
            circle_2_type: PLASMA_DEFAULT_CIRCLE_2_TYPE,
            circle_3_center: PLASMA_DEFAULT_CIRCLE_3_CENTER,
            circle_3: PLASMA_DEFAULT_CIRCLE_WEIGHT,
            circle_3_scale: PLASMA_DEFAULT_CIRCLE_SCALE,
            circle_3_type: PLASMA_DEFAULT_CIRCLE_3_TYPE,
            circle_4_center: PLASMA_DEFAULT_CIRCLE_4_CENTER,
            circle_4: PLASMA_DEFAULT_CIRCLE_WEIGHT,
            circle_4_scale: PLASMA_DEFAULT_CIRCLE_SCALE,
            circle_4_type: PLASMA_DEFAULT_CIRCLE_4_TYPE,
            scale: PLASMA_DEFAULT_SCALE,
            depth: PLASMA_DEFAULT_DEPTH,
            operation: PLASMA_DEFAULT_OPERATION,
        }
    }
}

impl Spec {
    fn build(self) -> Result<PlasmaGrade, PlasmaError> {
        PlasmaGrade::new(
            self.alpha_phase,
            self.phase,
            self.red_phase,
            self.green_phase,
            self.blue_phase,
            self.circle_1_center,
            self.circle_1,
            self.circle_1_scale,
            self.circle_1_type,
            self.circle_2_center,
            self.circle_2,
            self.circle_2_scale,
            self.circle_2_type,
            self.circle_3_center,
            self.circle_3,
            self.circle_3_scale,
            self.circle_3_type,
            self.circle_4_center,
            self.circle_4,
            self.circle_4_scale,
            self.circle_4_type,
            self.scale,
            self.depth,
            self.operation,
        )
    }
}

fn grade() -> PlasmaGrade {
    Spec::default().build().expect("schema defaults are valid")
}

fn grade_with(change: impl FnOnce(&mut Spec)) -> PlasmaGrade {
    let mut spec = Spec::default();
    change(&mut spec);
    spec.build().expect("valid test grade")
}

fn control_baseline() -> PlasmaGrade {
    grade_with(|s| {
        s.circle_1_type = 3;
        s.circle_2_type = 4;
        s.circle_3_type = 3;
        s.circle_4_type = 4;
    })
}

fn nearly(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1.0e-12_f64.max(b.abs() * 1.0e-12)
}

fn close_pixel(actual: [f32; 4], expected: [f64; 4]) -> bool {
    actual.iter().zip(expected).all(|(a, b)| ((*a as f64) - b).abs() <= 2.0e-6)
}

type GradeChange = Box<dyn Fn(&mut PlasmaGrade)>;

fn hash_of(grade: &PlasmaGrade) -> u64 {
    let mut hasher = DefaultHasher::new();
    grade.hash(&mut hasher);
    hasher.finish()
}

fn frame(
    grade: &PlasmaGrade,
    width: usize,
    height: usize,
) -> Result<(bool, Vec<[f32; 4]>), PlasmaError> {
    let mut pixels = vec![[123.0_f32, -17.0, 42.0, 9.0]; width * height];
    let changed = plasma_frame_f32(width, height, grade, &mut pixels)?;
    Ok((changed, pixels))
}

fn oracle_pixel(grade: &PlasmaGrade, x: usize, y: usize, width: usize, height: usize) -> [f64; 4] {
    let m = width.min(height) as f64;
    let half_width = width as f64 / 2.0;
    let half_height = height as f64 / 2.0;
    let px = (x as f64 + 0.5 - half_width) / m;
    let py = (y as f64 + 0.5 - half_height) / m;
    let centers = [
        grade.circle_1_center,
        grade.circle_2_center,
        grade.circle_3_center,
        grade.circle_4_center,
    ];
    let weights = [
        grade.circle_1,
        grade.circle_2,
        grade.circle_3,
        grade.circle_4,
    ];
    let radii = [
        grade.circle_1_scale,
        grade.circle_2_scale,
        grade.circle_3_scale,
        grade.circle_4_scale,
    ];
    let kinds = [
        grade.circle_1_type,
        grade.circle_2_type,
        grade.circle_3_type,
        grade.circle_4_type,
    ];
    let mut fields = [0.0_f64; 4];
    for n in 0..4 {
        let cx = (centers[n][0] - 0.5) * width as f64 / m;
        let cy = (centers[n][1] - 0.5) * height as f64 / m;
        let q = (px - cx).hypot(py - cy) / (0.25 * grade.scale * radii[n]);
        let mut sum = 0.0_f64;
        let mut norm = 0.0_f64;
        let mut weight = 1.0_f64;
        for tap in 0..=i64::from(grade.depth) {
            let qq = q + tap as f64 * 0.5;
            let profile = match kinds[n] {
                PlasmaCircleType::Rings => 0.5 + 0.5 * (TAU * 2.0 * qq).cos(),
                PlasmaCircleType::Bands => {
                    let frac = (2.0 * qq).fract().rem_euclid(1.0);
                    1.0 - (2.0 * frac - 1.0).abs()
                }
                PlasmaCircleType::Core => (-(4.0 * qq * qq)).exp(),
                PlasmaCircleType::Ripple => 1.0 / (1.0 + 4.0 * qq * qq),
            };
            sum += weight * profile;
            norm += weight;
            weight *= 0.5;
        }
        fields[n] = weights[n] * sum / norm;
    }
    let s = match grade.operation {
        PlasmaOperation::Average => fields.iter().sum::<f64>() / 4.0,
        PlasmaOperation::Maximum => fields.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        PlasmaOperation::Minimum => fields.iter().copied().fold(f64::INFINITY, f64::min),
        PlasmaOperation::Range => {
            let high = fields.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let low = fields.iter().copied().fold(f64::INFINITY, f64::min);
            high - low
        }
        PlasmaOperation::Product => fields.iter().product(),
    };
    let offsets = [
        grade.red_phase,
        grade.green_phase,
        grade.blue_phase,
        grade.alpha_phase,
    ];
    let baselines = [0.0, 1.0 / 3.0, 2.0 / 3.0, 0.0];
    let mut result = [0.0; 4];
    for channel in 0..4 {
        result[channel] = 0.5
            + 0.5 * (TAU * (2.0 * s + grade.phase + offsets[channel] + baselines[channel])).cos();
    }
    result
}

#[test]
fn schema_has_24_controls_in_contract_order_with_typed_enums() {
    const NAMES: [&str; 24] = [
        "alpha_phase",
        "phase",
        "red_phase",
        "green_phase",
        "blue_phase",
        "circle_1_center",
        "circle_1",
        "circle_1_scale",
        "circle_1_type",
        "circle_2_center",
        "circle_2",
        "circle_2_scale",
        "circle_2_type",
        "circle_3_center",
        "circle_3",
        "circle_3_scale",
        "circle_3_type",
        "circle_4_center",
        "circle_4",
        "circle_4_scale",
        "circle_4_type",
        "scale",
        "depth",
        "operation",
    ];
    let effect = crate::instantiate_effect_node(crate::EffectType::Plasma)
        .expect("Plasma instantiates from the builtin library");
    let mut properties = effect.properties.iter().collect::<Vec<_>>();
    assert_eq!(properties.len(), 24, "exactly 24 authored visual controls");
    properties.sort_by_key(|(_, property)| {
        property.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX)
    });
    for (index, (name, (_, property))) in NAMES.iter().zip(&properties).enumerate() {
        let descriptor = &property.descriptor;
        let parameter_id = crate::EffectType::Plasma
            .parameter_id(name)
            .expect("every listed parameter exists");
        assert_eq!(descriptor.schema.parameter_id, parameter_id);
        assert_eq!(descriptor.ui_metadata.display_order, Some(index as u32));
        assert!(descriptor.schema.message_id.ends_with(".label"));
        assert_eq!(
            descriptor.ui_metadata.group_name.as_deref(),
            Some(if index < 5 {
                "颜色"
            } else {
                "等离子圆形"
            })
        );
        if name.ends_with("_type") {
            let options = &descriptor.schema.enum_options;
            assert_eq!(
                options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
                ["1", "2", "3", "4"],
                "{name} exposes four stable type identities"
            );
            for option in options {
                assert!(!option.display_name.is_empty());
                assert_eq!(
                    option.message_id,
                    format!("mondrian.effect.plasma.{name}.{}", option.key)
                );
            }
        } else if *name == "operation" {
            let options = &descriptor.schema.enum_options;
            assert_eq!(
                options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
                ["0", "1", "2", "3", "4"]
            );
            for option in options {
                assert_eq!(
                    option.message_id,
                    format!("mondrian.effect.plasma.operation.{}", option.key)
                );
            }
        } else if !name.ends_with("_center") {
            assert!(descriptor.schema.enum_options.is_empty());
        }
        if *name == "circle_1" || *name == "circle_2" || *name == "circle_3" || *name == "circle_4"
        {
            assert_eq!(
                descriptor.schema.unit,
                mondrian_core::automation::ParameterUnit::Normalized
            );
        } else {
            assert_eq!(
                descriptor.schema.unit,
                mondrian_core::automation::ParameterUnit::Unitless
            );
        }
    }
    assert_eq!(grade(), PlasmaGrade::default());
}

#[test]
fn validation_rejects_every_out_of_domain_author_value_without_clamping() {
    assert_eq!(grade(), Spec::default().build().unwrap());

    for (change, expected) in [(0.049, "low scale"), (8.001, "high scale")] {
        let error = Spec { scale: change, ..Spec::default() }.build().unwrap_err();
        if expected == "low scale" || expected == "high scale" {
            assert!(matches!(error, PlasmaError::OutOfRange("scale")));
        }
    }
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let error = Spec { alpha_phase: value, ..Spec::default() }.build().unwrap_err();
        assert!(matches!(error, PlasmaError::NonFinite("alpha_phase")));
        let error = Spec {
            circle_1_center: [value, 0.0, 0.0],
            ..Spec::default()
        }
        .build()
        .unwrap_err();
        assert!(matches!(error, PlasmaError::NonFinite("circle_1_center")));
    }
    assert!(matches!(
        Spec { circle_1: -0.001, ..Spec::default() }.build().unwrap_err(),
        PlasmaError::OutOfRange("circle_1")
    ));
    assert!(matches!(
        Spec { circle_1: 1.001, ..Spec::default() }.build().unwrap_err(),
        PlasmaError::OutOfRange("circle_1")
    ));
    assert!(matches!(
        Spec { circle_1_scale: 0.0, ..Spec::default() }.build().unwrap_err(),
        PlasmaError::OutOfRange("circle_1_scale")
    ));
    assert!(matches!(
        Spec {
            circle_2_center: [2.001, 0.0, 0.0],
            ..Spec::default()
        }
        .build()
        .unwrap_err(),
        PlasmaError::OutOfRange("circle_2_center")
    ));
    assert!(matches!(
        Spec {
            circle_3_center: [0.0, -2.001, 0.0],
            ..Spec::default()
        }
        .build()
        .unwrap_err(),
        PlasmaError::OutOfRange("circle_3_center")
    ));
    for z in [-1.0, 1.0e-9] {
        assert!(matches!(
            Spec { circle_4_center: [0.0, 0.0, z], ..Spec::default() }.build().unwrap_err(),
            PlasmaError::InvalidCenterZ("circle_4_center")
        ));
    }
    for depth in [-1, 5] {
        assert!(matches!(
            Spec { depth, ..Spec::default() }.build().unwrap_err(),
            PlasmaError::OutOfRange("depth")
        ));
    }
    for kind in [0, 5] {
        assert!(matches!(
            Spec { circle_1_type: kind, ..Spec::default() }.build().unwrap_err(),
            PlasmaError::InvalidOption { field: "circle_1_type", .. }
        ));
    }
    assert!(matches!(
        Spec { operation: 5, ..Spec::default() }.build().unwrap_err(),
        PlasmaError::InvalidOption { field: "operation", .. }
    ));
    // Inclusive endpoints are valid, including off-frame centers.
    let _ = Spec {
        circle_1: 0.0,
        circle_1_scale: 0.05,
        circle_1_center: [-2.0, 2.0, -0.0],
        circle_2: 1.0,
        circle_2_scale: 8.0,
        scale: 8.0,
        depth: 4,
        operation: 4,
        ..Spec::default()
    }
    .build()
    .unwrap();
}

#[test]
fn phases_canonicalize_negative_zero_and_wrap_to_identical_identity() {
    let a = grade_with(|s| {
        s.alpha_phase = -0.25;
        s.phase = 100.75;
        s.red_phase = 1.75;
        s.green_phase = -0.0;
        s.blue_phase = 1.0e300;
    });
    let b = grade_with(|s| {
        s.alpha_phase = 0.75;
        s.phase = 0.75;
        s.red_phase = 0.75;
        s.green_phase = 0.0;
        s.blue_phase = 0.0;
    });
    assert_eq!(a, b);
    assert_eq!(hash_of(&a), hash_of(&b));
    let c = grade_with(|s| s.blue_phase = -1.0e-300);
    assert_eq!(c.blue_phase, 0.0);
    assert_eq!(c.blue_phase.to_bits(), 0.0_f64.to_bits());
    let d = grade_with(|s| s.alpha_phase = -1.0e300);
    assert!((0.0..1.0).contains(&d.alpha_phase));
    assert_eq!(hash_of(&a), hash_of(&a.clone()));
}

#[test]
fn private_profile_and_echo_functions_match_the_contract_oracle() {
    let qs = [0.0, 0.125, 0.25, 0.5, 1.0];
    let rings = [1.0, 0.5, 0.0, 1.0, 1.0];
    let bands = [0.0, 0.5, 1.0, 0.0, 0.0];
    let core = [
        1.0,
        0.939_413_062_8,
        0.778_800_783_1,
        0.367_879_441_2,
        0.018_315_638_9,
    ];
    let ripple = [1.0, 0.941_176_470_6, 0.8, 0.5, 0.2];
    for (q, expected) in qs.iter().zip(rings) {
        assert!(nearly(profile(PlasmaCircleType::Rings, *q), expected));
    }
    for (q, expected) in qs.iter().zip(bands) {
        assert!(nearly(profile(PlasmaCircleType::Bands, *q), expected));
    }
    for (q, expected) in qs.iter().zip(core) {
        assert!(
            (profile(PlasmaCircleType::Core, *q) - expected).abs() < 1.0e-9,
            "Core at {q}"
        );
    }
    for (q, expected) in qs.iter().zip(ripple) {
        assert!(
            (profile(PlasmaCircleType::Ripple, *q) - expected).abs() < 1.0e-9,
            "Ripple at {q}"
        );
    }
    for kind in [
        PlasmaCircleType::Rings,
        PlasmaCircleType::Bands,
        PlasmaCircleType::Core,
        PlasmaCircleType::Ripple,
    ] {
        assert_eq!(echo_profile(kind, 0.3, 0), profile(kind, 0.3));
        assert!(
            (echo_profile(kind, 0.3, 1)
                - (2.0 / 3.0 * profile(kind, 0.3) + 1.0 / 3.0 * profile(kind, 0.8)))
            .abs()
                < 1.0e-12
        );
        assert!(
            (echo_profile(kind, 0.3, 4)
                - ((16.0 / 31.0) * profile(kind, 0.3)
                    + (8.0 / 31.0) * profile(kind, 0.8)
                    + (4.0 / 31.0) * profile(kind, 1.3)
                    + (2.0 / 31.0) * profile(kind, 1.8)
                    + (1.0 / 31.0) * profile(kind, 2.3)))
            .abs()
                < 1.0e-12
        );
    }
    assert!((echo_profile(PlasmaCircleType::Core, 0.0, 1) - 0.789_293_147_1).abs() < 1.0e-9);
    assert!((echo_profile(PlasmaCircleType::Ripple, 0.0, 1) - 5.0 / 6.0).abs() < 1.0e-12);
    assert_eq!(echo_profile(PlasmaCircleType::Rings, 0.0, 1), 1.0);
    assert_eq!(echo_profile(PlasmaCircleType::Bands, 0.0, 1), 0.0);
}

#[test]
fn private_combine_operations_match_the_contract_oracle() {
    let v = [0.1, 0.4, 0.7, 0.9];
    assert!(nearly(combine_fields(PlasmaOperation::Average, v), 0.525));
    assert!(nearly(combine_fields(PlasmaOperation::Maximum, v), 0.9));
    assert!(nearly(combine_fields(PlasmaOperation::Minimum, v), 0.1));
    assert!(nearly(combine_fields(PlasmaOperation::Range, v), 0.8));
    assert!((combine_fields(PlasmaOperation::Product, v) - 0.0252).abs() < 1.0e-15);
    let constant = [0.3; 4];
    assert!(nearly(
        combine_fields(PlasmaOperation::Average, constant),
        0.3
    ));
    assert!(nearly(
        combine_fields(PlasmaOperation::Range, constant),
        0.0
    ));
    assert_eq!(
        combine_fields(PlasmaOperation::Product, [0.4, 0.5, 0.0, 0.9]),
        0.0
    );
    assert_eq!(
        combine_fields(PlasmaOperation::Minimum, [0.4, 0.0, 0.5, 0.9]),
        0.0
    );
}

#[test]
fn rendered_pixels_match_the_independent_f64_oracle_for_odd_and_even_extents() {
    let grade = grade();
    for (width, height) in [(1, 1), (3, 2), (7, 3), (4, 2), (16, 9)] {
        let (changed, output) = frame(&grade, width, height).unwrap();
        assert!(changed);
        for y in 0..height {
            for x in 0..width {
                let expected = oracle_pixel(&grade, x, y, width, height);
                let actual = output[y * width + x];
                assert!(
                    close_pixel(actual, expected),
                    "{width}x{height} at ({x},{y}): actual {actual:?}, expected {expected:?}"
                );
                assert!(actual.iter().all(|channel| channel.is_finite()));
            }
        }
    }
}

#[test]
fn default_render_is_procedural_nonuniform_and_keeps_straight_rgba() {
    let (_, output) = frame(&grade(), 32, 18).unwrap();
    assert_ne!(output[0], output[output.len() / 2]);
    assert!(output.windows(2).any(|pair| pair[0] != pair[1]));
    let min_alpha = output.iter().map(|pixel| pixel[3]).fold(f32::INFINITY, f32::min);
    let max_alpha = output.iter().map(|pixel| pixel[3]).fold(f32::NEG_INFINITY, f32::max);
    assert!(min_alpha < 0.05 && max_alpha > 0.5);
    assert!(output.iter().all(|pixel| pixel.iter().all(|c| (0.0..=1.0).contains(c))));
    assert!(!output.iter().all(|pixel| pixel[3] == 1.0));
}

#[test]
fn zero_weights_emit_the_phase_color_for_every_operation_and_depth() {
    for operation in 0..=4 {
        let grade = grade_with(|s| {
            s.circle_1 = 0.0;
            s.circle_2 = 0.0;
            s.circle_3 = 0.0;
            s.circle_4 = 0.0;
            s.operation = operation;
            s.depth = 4;
        });
        let (changed, output) = frame(&grade, 5, 3).unwrap();
        assert!(changed);
        let offsets = [
            grade.red_phase,
            grade.green_phase,
            grade.blue_phase,
            grade.alpha_phase,
        ];
        let baselines = [0.0, 1.0 / 3.0, 2.0 / 3.0, 0.0];
        let expected = std::array::from_fn::<f64, 4, _>(|channel| {
            0.5 + 0.5 * (TAU * (grade.phase + offsets[channel] + baselines[channel])).cos()
        });
        assert!((expected[3] - 0.038_060_233_744_031_09).abs() < 1.0e-10);
        for pixel in &output {
            assert!(close_pixel(*pixel, expected));
        }
    }
}

#[test]
fn each_of_the_24_controls_changes_a_valid_rendered_frame() {
    let baseline = frame(&control_baseline(), 24, 16).unwrap().1;
    let mut changes: Vec<(&str, GradeChange)> = vec![
        ("alpha_phase", Box::new(|g| g.alpha_phase = 0.3)),
        ("phase", Box::new(|g| g.phase = 0.2)),
        ("red_phase", Box::new(|g| g.red_phase = 0.2)),
        ("green_phase", Box::new(|g| g.green_phase = 0.3)),
        ("blue_phase", Box::new(|g| g.blue_phase = 0.4)),
        ("circle_1_center", Box::new(|g| g.circle_1_center[0] = 0.2)),
        ("circle_1", Box::new(|g| g.circle_1 = 0.4)),
        ("circle_1_scale", Box::new(|g| g.circle_1_scale = 0.6)),
        (
            "circle_1_type",
            Box::new(|g| g.circle_1_type = PlasmaCircleType::Ripple),
        ),
        ("circle_2_center", Box::new(|g| g.circle_2_center[1] = 0.2)),
        ("circle_2", Box::new(|g| g.circle_2 = 0.4)),
        ("circle_2_scale", Box::new(|g| g.circle_2_scale = 0.6)),
        (
            "circle_2_type",
            Box::new(|g| g.circle_2_type = PlasmaCircleType::Core),
        ),
        ("circle_3_center", Box::new(|g| g.circle_3_center[0] = 0.2)),
        ("circle_3", Box::new(|g| g.circle_3 = 0.4)),
        ("circle_3_scale", Box::new(|g| g.circle_3_scale = 0.6)),
        (
            "circle_3_type",
            Box::new(|g| g.circle_3_type = PlasmaCircleType::Ripple),
        ),
        ("circle_4_center", Box::new(|g| g.circle_4_center[1] = 0.2)),
        ("circle_4", Box::new(|g| g.circle_4 = 0.4)),
        ("circle_4_scale", Box::new(|g| g.circle_4_scale = 0.6)),
        (
            "circle_4_type",
            Box::new(|g| g.circle_4_type = PlasmaCircleType::Core),
        ),
        ("scale", Box::new(|g| g.scale = 0.5)),
        ("depth", Box::new(|g| g.depth = 1)),
        (
            "operation",
            Box::new(|g| g.operation = PlasmaOperation::Maximum),
        ),
    ];
    let mut covered = std::collections::BTreeSet::new();
    for (name, change) in changes.drain(..) {
        let mut variant = control_baseline();
        change(&mut variant);
        let changed = frame(&variant, 24, 16).unwrap().1;
        assert!(changed != baseline, "control {name} has no visible effect");
        covered.insert(name);
    }
    assert_eq!(covered.len(), 24);
}

#[test]
fn changing_only_one_phase_changes_only_that_color_channel() {
    let base = frame(&grade(), 8, 6).unwrap().1;
    for (name, channel) in [
        ("alpha_phase", 3usize),
        ("red_phase", 0),
        ("green_phase", 1),
        ("blue_phase", 2),
    ] {
        let grade = grade_with(|s| match name {
            "alpha_phase" => s.alpha_phase = 0.25,
            "red_phase" => s.red_phase = 0.25,
            "green_phase" => s.green_phase = 0.25,
            _ => s.blue_phase = 0.25,
        });
        let changed = frame(&grade, 8, 6).unwrap().1;
        for (index, (before, after)) in base.iter().zip(&changed).enumerate() {
            for component in 0..4 {
                if component == channel {
                    continue;
                }
                assert_eq!(
                    before[component], after[component],
                    "{name} pixel {index} channel {component}"
                );
            }
        }
        assert!(base != changed);
    }
}

#[test]
fn hash_covers_all_24_controls_and_is_stable_across_render_and_debug() {
    let base = grade();
    let base_hash = hash_of(&base);
    assert_eq!(base_hash, hash_of(&grade()));
    let _ = format!("{base:?}");
    assert_eq!(base_hash, hash_of(&base));

    let mut variants = Vec::new();
    macro_rules! variant {
        ($change:expr) => {{
            let mut grade = grade();
            $change(&mut grade);
            variants.push(hash_of(&grade));
        }};
    }
    variant!(|g: &mut PlasmaGrade| g.alpha_phase = 0.3);
    variant!(|g: &mut PlasmaGrade| g.phase = 0.2);
    variant!(|g: &mut PlasmaGrade| g.red_phase = 0.2);
    variant!(|g: &mut PlasmaGrade| g.green_phase = 0.3);
    variant!(|g: &mut PlasmaGrade| g.blue_phase = 0.4);
    variant!(|g: &mut PlasmaGrade| g.circle_1_center[0] += 0.01);
    variant!(|g: &mut PlasmaGrade| g.circle_2_center[1] -= 0.01);
    variant!(|g: &mut PlasmaGrade| g.circle_3_center[0] += 0.01);
    variant!(|g: &mut PlasmaGrade| g.circle_4_center[1] -= 0.01);
    variant!(|g: &mut PlasmaGrade| g.circle_1 = 0.5);
    variant!(|g: &mut PlasmaGrade| g.circle_2 = 0.5);
    variant!(|g: &mut PlasmaGrade| g.circle_3 = 0.5);
    variant!(|g: &mut PlasmaGrade| g.circle_4 = 0.5);
    variant!(|g: &mut PlasmaGrade| g.circle_1_scale = 0.5);
    variant!(|g: &mut PlasmaGrade| g.circle_2_scale = 0.5);
    variant!(|g: &mut PlasmaGrade| g.circle_3_scale = 0.5);
    variant!(|g: &mut PlasmaGrade| g.circle_4_scale = 0.5);
    variant!(|g: &mut PlasmaGrade| g.circle_1_type = PlasmaCircleType::Core);
    variant!(|g: &mut PlasmaGrade| g.circle_2_type = PlasmaCircleType::Rings);
    variant!(|g: &mut PlasmaGrade| g.circle_3_type = PlasmaCircleType::Core);
    variant!(|g: &mut PlasmaGrade| g.circle_4_type = PlasmaCircleType::Ripple);
    variant!(|g: &mut PlasmaGrade| g.scale = 0.5);
    variant!(|g: &mut PlasmaGrade| g.depth = 2);
    variant!(|g: &mut PlasmaGrade| g.operation = PlasmaOperation::Product);
    assert_eq!(variants.len(), 24);
    for (index, variant) in variants.iter().enumerate() {
        assert_ne!(
            base_hash, *variant,
            "field variant {index} must affect identity"
        );
    }
}

#[test]
fn extents_empty_buffers_and_checked_overflow_have_bounded_contract() {
    let grade = grade();
    let mut untouched = vec![[7.0, 8.0, 9.0, 10.0]; 3];
    let before = untouched.clone();
    assert!(!plasma_frame_f32(0, 9, &grade, &mut untouched).unwrap());
    assert!(!plasma_frame_f32(9, 0, &grade, &mut untouched).unwrap());
    assert_eq!(untouched, before);
    assert!(matches!(
        plasma_frame_f32(1, 1, &grade, &mut [before[0]; 2]),
        Err(PlasmaError::InvalidPixelBuffer)
    ));
    let mut no_buffer = [];
    assert!(matches!(
        plasma_frame_f32(u32::MAX as usize + 1, 1, &grade, &mut no_buffer),
        Err(PlasmaError::ExtentOverflow)
    ));
    assert!(matches!(
        plasma_frame_f32(65_536, 65_536, &grade, &mut no_buffer),
        Err(PlasmaError::ExtentOverflow)
    ));
    let mut one = [[123.0_f32; 4]; 1];
    assert!(plasma_frame_f32(1, 1, &grade, &mut one).unwrap());
    assert!(one[0].iter().all(|channel| *channel != 123.0));

    let mut empty = [[4.0_f32, 5.0, 6.0, 7.0]; 2];
    let mut checkpoints = 0;
    assert!(
        !apply_plasma_f32_controlled::<()>(&mut empty, 0, 2, &grade, &mut || {
            checkpoints += 1;
            Ok(())
        })
        .unwrap()
    );
    assert_eq!(checkpoints, 0);
    assert_eq!(empty, [[4.0, 5.0, 6.0, 7.0]; 2]);
}

#[test]
fn controlled_renderer_cancels_before_and_after_stride_without_committing_partial_frame() {
    let grade = grade();
    let width = 128;
    let height = 32;
    assert_eq!(width * height, PLASMA_CHECKPOINT_STRIDE);
    // First successful non-empty render writes 4096 pixels and calls the
    // checkpoint before work and after the final stride boundary.
    let mut output = vec![[91.0_f32, 92.0, 93.0, 94.0]; width * height];
    let mut checkpoints = 0;
    assert_eq!(
        apply_plasma_f32_controlled::<()>(&mut output, width, height, &grade, &mut || {
            checkpoints += 1;
            // Cancelling on the second call happens after all pixels were
            // rendered into the private plane, so publication must not occur.
            if checkpoints == 2 {
                Err(())
            } else {
                Ok(())
            }
        })
        .map_err(|_| ()),
        Err(())
    );
    assert_eq!(checkpoints, 2);
    assert!(output.iter().all(|pixel| *pixel == [91.0, 92.0, 93.0, 94.0]));

    let mut output = vec![[91.0_f32, 92.0, 93.0, 94.0]; width * height];
    let mut checkpoints = 0;
    assert!(
        apply_plasma_f32_controlled::<()>(&mut output, width, height, &grade, &mut || {
            checkpoints += 1;
            Ok(())
        })
        .unwrap()
    );
    assert_eq!(checkpoints, 2);
    assert!(output.iter().any(|pixel| *pixel != [91.0, 92.0, 93.0, 94.0]));
    let mut raw = vec![[0.0_f32; 4]; width * height];
    assert!(plasma_frame_f32(width, height, &grade, &mut raw).unwrap());
    assert_eq!(output, raw, "atomic path publishes exactly the raw frame");

    // No checkpoint, no allocation and no byte of output changes for a
    // pre-cancelled empty frame.
    let mut output = vec![[91.0_f32; 4]; 2];
    let mut abandoned = 0;
    assert!(
        !apply_plasma_f32_controlled::<&str>(&mut output, 0, 7, &grade, &mut || {
            abandoned += 1;
            Err("stop")
        })
        .unwrap()
    );
    assert_eq!(abandoned, 0);
    assert_eq!(output, [[91.0; 4]; 2]);
}

#[test]
fn raw_renderer_is_deterministic_and_controlled_render_matches_it_bitwise() {
    let mut first = vec![[0.0_f32; 4]; 80 * 45];
    let mut second = vec![[1.0_f32; 4]; 80 * 45];
    assert!(plasma_frame_f32(80, 45, &grade(), &mut first).unwrap());
    assert!(plasma_frame_f32(80, 45, &grade(), &mut second).unwrap());
    assert_eq!(first, second);
    let mut third = vec![[3.0_f32; 4]; first.len()];
    assert!(
        apply_plasma_f32_controlled::<()>(&mut third, 80, 45, &grade(), &mut || Ok(())).unwrap()
    );
    assert_eq!(first, third);
}

#[test]
fn graph_emits_one_cpu_only_full_frame_plasma_node_and_overwrites_input() {
    let effect = crate::instantiate_effect_node(crate::EffectType::Plasma).expect("Plasma builtin");
    let definition = crate::effect_definition(&crate::EffectType::Plasma).expect("definition");
    let contract = definition.execution_contract();
    assert_eq!(
        contract.execution_modes,
        crate::EffectExecutionModes::CPU_F32
    );
    assert_eq!(
        contract.roi_propagation,
        crate::EffectRoiPropagation::FullFrame
    );
    let program =
        crate::PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
            .expect("default program prepares");
    let compiled = program.evaluate(TimelineTime::ZERO).expect("evaluate");
    assert!(!compiled.graph().is_identity());
    assert!(compiled.auxiliary_inputs().is_empty());
    let mut plasma_nodes = compiled.graph().nodes.iter().filter(|node| {
        matches!(
            &node.kind,
            crate::EffectGraphNodeKind::UnaryEffect {
                op: crate::EffectRenderOp::Plasma { .. },
                ..
            }
        )
    });
    let node = plasma_nodes.next().expect("one Plasma generator node");
    assert!(plasma_nodes.next().is_none());
    assert_eq!(
        compiled.node_execution_modes(node.id),
        Some(crate::EffectExecutionModes::CPU_F32)
    );
    match &node.kind {
        crate::EffectGraphNodeKind::UnaryEffect {
            op: op @ crate::EffectRenderOp::Plasma { grade: compiled_grade },
            ..
        } => {
            assert_eq!(*compiled_grade, grade());
            assert_eq!(op.estimated_cost(), 10);
        }
        other => panic!("unexpected Plasma node: {other:?}"),
    }
    let width = 24_u32;
    let height = 16_u32;
    let input = vec![[0.25_f32, -1.0, 2.0, 0.75]; (width * height) as usize];
    let format = crate::EffectValueFormat::new(
        crate::EffectWorkingPrecision::Float32,
        crate::EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let view = crate::EffectFloatFrameView::new(
        crate::EffectFrameExtent::new(width, height),
        format,
        ImageSampling::UNIT_SQUARE,
        &input,
    );
    let output = crate::apply_compiled_effect_graph_rgba_f32(view, &compiled, 0)
        .expect("execute Plasma graph");
    let raw = frame(&grade(), width as usize, height as usize).unwrap().1;
    assert_eq!(output.pixels(), raw.as_slice());
}

#[test]
fn graph_builder_honours_each_property_value_kind() {
    let mutations = [
        ("scale", PropertyValue::Double(0.5)),
        ("depth", PropertyValue::Int(2)),
        ("operation", PropertyValue::Enum("4".to_owned())),
        (
            "circle_1_center",
            PropertyValue::DoubleVec3([-0.75, 1.25, 0.0]),
        ),
    ];
    for (name, value) in mutations {
        let mut effect = crate::instantiate_effect_node(crate::EffectType::Plasma).unwrap();
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: crate::EffectType::Plasma.property_path(name),
                value: value.clone(),
            })
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let program =
            crate::PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
                .unwrap();
        let compiled = program.evaluate(TimelineTime::ZERO).unwrap();
        let node = compiled
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                crate::EffectGraphNodeKind::UnaryEffect {
                    op: crate::EffectRenderOp::Plasma { grade },
                    ..
                } => Some(grade),
                _ => None,
            })
            .expect("Plasma node");
        let expected = match name {
            "scale" => grade_with(|s| s.scale = 0.5),
            "depth" => grade_with(|s| s.depth = 2),
            "operation" => grade_with(|s| s.operation = 4),
            _ => grade_with(|s| s.circle_1_center = [-0.75, 1.25, 0.0]),
        };
        assert_eq!(*node, expected, "mutated {name}");
        let input = vec![[0.0_f32; 4]; 12 * 8];
        let view = crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(12, 8),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            &input,
        );
        let output = crate::apply_compiled_effect_graph_rgba_f32(view, &compiled, 0).unwrap();
        let raw = frame(&expected, 12, 8).unwrap().1;
        assert_eq!(output.pixels(), raw.as_slice(), "render after {name}");
    }
}

#[test]
fn authoring_rejects_wrong_property_types_and_unknown_option_keys() {
    let rejected = [
        ("scale", PropertyValue::Int(1)),
        ("scale", PropertyValue::Text("0.5".to_owned())),
        ("depth", PropertyValue::Double(1.0)),
        ("operation", PropertyValue::Int(0)),
        ("operation", PropertyValue::Enum("average".to_owned())),
        ("operation", PropertyValue::Enum("5".to_owned())),
        ("circle_1_center", PropertyValue::Double(0.5)),
        ("circle_1_center", PropertyValue::DoubleVec2([0.5, 0.5])),
        (
            "circle_1_center",
            PropertyValue::DoubleVec3([0.5, 0.5, 0.25]),
        ),
    ];
    for (name, value) in rejected {
        let mut effect = crate::instantiate_effect_node(crate::EffectType::Plasma).unwrap();
        let result = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: crate::EffectType::Plasma.property_path(name),
            value: value.clone(),
        });
        assert!(result.is_err(), "{name} must reject {value:?}");
    }
}

#[test]
fn invalid_authored_plasma_state_fails_build_instead_of_clamping() {
    let mut effect = crate::instantiate_effect_node(crate::EffectType::Plasma).unwrap();
    let result = effect.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: crate::EffectType::Plasma.property_path("scale"),
        value: PropertyValue::Double(0.0),
    });
    assert!(result.is_err(), "zero scale must be rejected at authoring");
    // A valid empty frame still gets the schema default generator. The raw
    // helper returns false before touching the caller's buffer.
    let mut no_pixels = [];
    assert!(!plasma_frame_f32(0, 0, &grade(), &mut no_pixels).unwrap());
    // Types that cannot enter the validated grade are rejected with errors;
    // callers never receive a silently clamped grade.
    let invalid = PlasmaGrade::new(
        f64::NAN,
        0.0,
        0.0,
        0.0,
        0.0,
        [0.0, 0.0, 0.0],
        1.0,
        1.0,
        1,
        [0.0, 0.0, 0.0],
        1.0,
        1.0,
        1,
        [0.0, 0.0, 0.0],
        1.0,
        1.0,
        1,
        [0.0, 0.0, 0.0],
        1.0,
        1.0,
        1,
        1.0,
        0,
        0,
    );
    assert!(invalid.is_err());
}

use super::*;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::Hasher;

#[derive(Clone, Copy, Debug)]
struct Args {
    grid_spacing: f64,
    ball_size: f64,
    coloring: u8,
    shading: f64,
    scatter: f64,
    scatter_motion: f64,
    displace: f64,
    displace_property: u8,
    twist_angle: f64,
    twist_property: u8,
    rotation_axis: u8,
    rotation: f64,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            grid_spacing: BALL_ACTION_DEFAULT_GRID_SPACING,
            ball_size: BALL_ACTION_DEFAULT_BALL_SIZE,
            coloring: BALL_ACTION_DEFAULT_COLORING,
            shading: BALL_ACTION_DEFAULT_SHADING,
            scatter: BALL_ACTION_DEFAULT_SCATTER,
            scatter_motion: BALL_ACTION_DEFAULT_SCATTER_MOTION,
            displace: BALL_ACTION_DEFAULT_DISPLACE,
            displace_property: BALL_ACTION_DEFAULT_DISPLACE_PROPERTY,
            twist_angle: BALL_ACTION_DEFAULT_TWIST_ANGLE,
            twist_property: BALL_ACTION_DEFAULT_TWIST_PROPERTY,
            rotation_axis: BALL_ACTION_DEFAULT_ROTATION_AXIS,
            rotation: BALL_ACTION_DEFAULT_ROTATION,
        }
    }
}

impl Args {
    fn build(self) -> Result<BallActionGrade, BallActionError> {
        BallActionGrade::new(
            self.grid_spacing,
            self.ball_size,
            self.coloring,
            self.shading,
            self.scatter,
            self.scatter_motion,
            self.displace,
            self.displace_property,
            self.twist_angle,
            self.twist_property,
            self.rotation_axis,
            self.rotation,
        )
    }

    fn grade(self) -> BallActionGrade {
        self.build().expect("valid Ball Action arguments")
    }
}

fn unlit() -> Args {
    Args { shading: 0.0, ..Args::default() }
}

fn hash_of(grade: &BallActionGrade) -> u64 {
    let mut hasher = DefaultHasher::new();
    grade.hash_signature(&mut hasher);
    hasher.finish()
}

fn close(actual: f64, expected: f64, tolerance: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{what}: actual {actual}, expected {expected} (tolerance {tolerance})"
    );
}

fn render_with(
    width: usize,
    height: usize,
    input: &[[f32; 4]],
    grade: &BallActionGrade,
) -> Vec<[f32; 4]> {
    let mut output = vec![[0.0_f32; 4]; width * height];
    assert_eq!(
        ball_action_frame_f32(input, &mut output, width, height, grade),
        Ok(true)
    );
    output
}

fn render(width: usize, height: usize, input: &[[f32; 4]], args: Args) -> Vec<[f32; 4]> {
    render_with(width, height, input, &args.grade())
}

fn uniform(width: usize, height: usize, pixel: [f32; 4]) -> Vec<[f32; 4]> {
    vec![pixel; width * height]
}

fn hit_count(center_x: f64, center_y: f64, radius: f64, x: usize, y: usize) -> u32 {
    let mut hits = 0_u32;
    for offset_y in SAMPLE_OFFSETS {
        let dy = y as f64 + offset_y - center_y;
        for offset_x in SAMPLE_OFFSETS {
            let dx = x as f64 + offset_x - center_x;
            if dx * dx + dy * dy <= radius * radius {
                hits += 1;
            }
        }
    }
    hits
}

fn coverage(center_x: f64, center_y: f64, radius: f64, x: usize, y: usize) -> f64 {
    f64::from(hit_count(center_x, center_y, radius, x, y)) / 16.0
}

/// Alpha after painting opaque-source balls in row-major order with source-over.
fn overlay_alpha(centers: &[(f64, f64)], radius: f64, width: usize, height: usize) -> Vec<f64> {
    let mut alphas = vec![0.0_f64; width * height];
    for &(center_x, center_y) in centers {
        for y in 0..height {
            for x in 0..width {
                let a = coverage(center_x, center_y, radius, x, y);
                let index = y * width + x;
                alphas[index] = a + alphas[index] * (1.0 - a);
            }
        }
    }
    alphas
}

fn assert_alpha_equals(output: &[[f32; 4]], expected: &[f64], what: &str) {
    assert_eq!(output.len(), expected.len());
    for (index, (pixel, alpha)) in output.iter().zip(expected).enumerate() {
        close(
            f64::from(pixel[3]),
            *alpha,
            2e-5,
            &format!("{what} alpha at {index}"),
        );
    }
}

fn apply(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn assert_vector_close(actual: [f64; 3], expected: [f64; 3], what: &str) {
    for axis in 0..3 {
        close(
            actual[axis],
            expected[axis],
            1e-9,
            &format!("{what} component {axis}"),
        );
    }
}

fn pattern(width: usize, height: usize) -> Vec<[f32; 4]> {
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            pixels.push([
                (x as f32 + 1.0) / (width as f32 + 1.0),
                (y as f32 + 1.0) / (height as f32 + 1.0),
                ((x + 2 * y) as f32 % 5.0) / 5.0,
                0.4 + 0.6 * (((x + y) % 3) as f32 / 2.0),
            ]);
        }
    }
    pixels
}

#[test]
fn defaults_are_exact_and_match_the_workbook_order() {
    let defaults = BallActionGrade::default();
    assert_eq!(defaults.grid_spacing(), 5.0);
    assert_eq!(defaults.ball_size(), 100.0);
    assert_eq!(defaults.coloring(), BallActionColoring::Balanced);
    assert_eq!(defaults.shading(), -75.0);
    assert_eq!(defaults.scatter(), 0.0);
    assert_eq!(defaults.scatter_motion(), 0.0);
    assert_eq!(defaults.displace(), 0.0);
    assert_eq!(
        defaults.displace_property(),
        BallActionDisplaceProperty::Brightness
    );
    assert_eq!(defaults.twist_angle(), 0.0);
    assert_eq!(
        defaults.twist_property(),
        BallActionTwistProperty::HorizontalPosition
    );
    assert_eq!(defaults.rotation_axis(), BallActionRotationAxis::XAxis);
    assert_eq!(defaults.rotation(), 0.0);
    assert_eq!(Args::default().build(), Ok(defaults));
}

#[test]
fn grade_validation_accepts_inclusive_boundaries_and_unbounded_fields() {
    fn check(
        base: Args,
        field: &'static str,
        min: Option<f64>,
        max: Option<f64>,
        set: impl Fn(&mut Args, f64),
    ) {
        if let Some(min) = min {
            let mut args = base;
            set(&mut args, min);
            assert!(
                args.build().is_ok(),
                "{field}: minimum {min} must be accepted"
            );
            set(&mut args, min - 1.0);
            assert_eq!(args.build(), Err(BallActionError::OutOfRange(field)));
        }
        if let Some(max) = max {
            let mut args = base;
            set(&mut args, max);
            assert!(
                args.build().is_ok(),
                "{field}: maximum {max} must be accepted"
            );
            set(&mut args, max + 1.0);
            assert_eq!(args.build(), Err(BallActionError::OutOfRange(field)));
        }
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut args = base;
            set(&mut args, bad);
            assert_eq!(args.build(), Err(BallActionError::NonFinite(field)));
        }
    }

    let base = Args::default();
    check(base, "grid_spacing", Some(0.0), Some(50.0), |a, v| {
        a.grid_spacing = v
    });
    check(base, "ball_size", Some(0.0), Some(2000.0), |a, v| {
        a.ball_size = v
    });
    check(base, "shading", Some(-100.0), Some(100.0), |a, v| {
        a.shading = v
    });
    check(base, "scatter", Some(-1024.0), Some(1024.0), |a, v| {
        a.scatter = v
    });
    check(base, "scatter_motion", None, None, |a, v| {
        a.scatter_motion = v
    });
    check(base, "displace", Some(-1024.0), Some(1024.0), |a, v| {
        a.displace = v
    });
    check(base, "twist_angle", None, None, |a, v| a.twist_angle = v);
    check(base, "rotation", None, None, |a, v| a.rotation = v);

    for field_and_huge in [
        ("scatter_motion", 1.0e300_f64),
        ("twist_angle", -1.0e300_f64),
        ("rotation", 1.0e300_f64),
    ] {
        let mut args = base;
        match field_and_huge.0 {
            "scatter_motion" => args.scatter_motion = field_and_huge.1,
            "twist_angle" => args.twist_angle = field_and_huge.1,
            _ => args.rotation = field_and_huge.1,
        }
        let grade = args.build().expect("unbounded finite fields accept huge magnitudes");
        match field_and_huge.0 {
            "scatter_motion" => assert_eq!(grade.scatter_motion(), field_and_huge.1),
            "twist_angle" => assert_eq!(grade.twist_angle(), field_and_huge.1),
            _ => assert_eq!(grade.rotation(), field_and_huge.1),
        }
    }

    assert_eq!(
        BallActionError::NonFinite("ball_size").to_string(),
        "ball action ball_size must be finite"
    );
    assert_eq!(
        BallActionError::OutOfRange("shading").to_string(),
        "ball action shading is outside its authored range"
    );
}

#[test]
fn grade_rejects_out_of_table_option_codes_for_every_enum_control() {
    let base = Args::default();

    for code in 0_u8..=255 {
        let mut args = base;
        args.coloring = code;
        match code {
            1..=3 => assert!(args.build().is_ok(), "coloring code {code} must be valid"),
            _ => assert_eq!(
                args.build(),
                Err(BallActionError::InvalidOption { field: "coloring", code })
            ),
        }
        let mut args = base;
        args.displace_property = code;
        match code {
            1..=9 => assert!(
                args.build().is_ok(),
                "displace property {code} must be valid"
            ),
            _ => assert_eq!(
                args.build(),
                Err(BallActionError::InvalidOption { field: "displace_property", code })
            ),
        }
        let mut args = base;
        args.twist_property = code;
        match code {
            1..=13 => assert!(args.build().is_ok(), "twist property {code} must be valid"),
            _ => assert_eq!(
                args.build(),
                Err(BallActionError::InvalidOption { field: "twist_property", code })
            ),
        }
        let mut args = base;
        args.rotation_axis = code;
        match code {
            1..=9 => assert!(args.build().is_ok(), "rotation axis {code} must be valid"),
            _ => assert_eq!(
                args.build(),
                Err(BallActionError::InvalidOption { field: "rotation_axis", code })
            ),
        }
    }

    assert!(
        BallActionError::InvalidOption { field: "coloring", code: 7 }
            .to_string()
            .contains("code 7")
    );
}

#[test]
fn option_tables_are_complete_distinct_and_bilingual() {
    fn inspect(
        options: &[BallActionOption],
        expected_len: usize,
        lookup: impl Fn(u8) -> Option<u8>,
        key_lookup: impl Fn(&str) -> Option<u8>,
    ) {
        assert_eq!(options.len(), expected_len);
        let mut codes = HashSet::new();
        let mut english = HashSet::new();
        let mut chinese = HashSet::new();
        for (index, option) in options.iter().enumerate() {
            assert_eq!(
                option.code,
                u8::try_from(index + 1).expect("small option table")
            );
            assert!(codes.insert(option.code));
            assert!(!option.en.trim().is_empty());
            assert!(!option.zh.trim().is_empty());
            assert!(
                english.insert(option.en),
                "duplicate English label {}",
                option.en
            );
            assert!(
                chinese.insert(option.zh),
                "duplicate Chinese label {}",
                option.zh
            );
            assert_eq!(lookup(option.code), Some(option.code));
            assert_eq!(key_lookup(&option.code.to_string()), Some(option.code));
            assert_eq!(
                lookup(option.code + 1),
                if index + 1 == expected_len {
                    None
                } else {
                    Some(option.code + 1)
                }
            );
        }
        assert_eq!(lookup(0), None);
        assert_eq!(key_lookup("0"), None);
        assert_eq!(key_lookup(""), None);
        assert_eq!(key_lookup(" 1"), None);
        assert_eq!(key_lookup("01"), lookup(1));
    }

    inspect(
        &BALL_ACTION_COLORING_OPTIONS,
        3,
        |code| BallActionColoring::from_code(code).map(BallActionColoring::code),
        |key| BallActionColoring::from_key(key).map(BallActionColoring::code),
    );
    inspect(
        &BALL_ACTION_DISPLACE_PROPERTY_OPTIONS,
        9,
        |code| BallActionDisplaceProperty::from_code(code).map(BallActionDisplaceProperty::code),
        |key| BallActionDisplaceProperty::from_key(key).map(BallActionDisplaceProperty::code),
    );
    inspect(
        &BALL_ACTION_TWIST_PROPERTY_OPTIONS,
        13,
        |code| BallActionTwistProperty::from_code(code).map(BallActionTwistProperty::code),
        |key| BallActionTwistProperty::from_key(key).map(BallActionTwistProperty::code),
    );
    inspect(
        &BALL_ACTION_ROTATION_AXIS_OPTIONS,
        9,
        |code| BallActionRotationAxis::from_code(code).map(BallActionRotationAxis::code),
        |key| BallActionRotationAxis::from_key(key).map(BallActionRotationAxis::code),
    );

    for code in 1..=3 {
        let coloring = BallActionColoring::from_code(code).expect("coloring option");
        assert_eq!(
            coloring.option(),
            &BALL_ACTION_COLORING_OPTIONS[usize::from(code - 1)]
        );
    }
    for code in 1..=9 {
        let displace = BallActionDisplaceProperty::from_code(code).expect("displace option");
        assert_eq!(
            displace.option(),
            &BALL_ACTION_DISPLACE_PROPERTY_OPTIONS[usize::from(code - 1)]
        );
        let rotation = BallActionRotationAxis::from_code(code).expect("rotation option");
        assert_eq!(
            rotation.option(),
            &BALL_ACTION_ROTATION_AXIS_OPTIONS[usize::from(code - 1)]
        );
    }
    for code in 1..=13 {
        let twist = BallActionTwistProperty::from_code(code).expect("twist option");
        assert_eq!(
            twist.option(),
            &BALL_ACTION_TWIST_PROPERTY_OPTIONS[usize::from(code - 1)]
        );
    }
    assert_eq!(BALL_ACTION_COLORING_OPTIONS[1].en, "Balanced");
    assert_eq!(BALL_ACTION_COLORING_OPTIONS[1].zh, "均衡");
}

#[test]
fn negative_zero_canonicalizes_to_one_stored_value_and_one_identity() {
    let positive = BallActionGrade::new(0.0, 0.0, 2, 0.0, 0.0, 0.0, 0.0, 4, 0.0, 1, 1, 0.0)
        .expect("all-zero numeric grade");
    let negative = BallActionGrade::new(-0.0, -0.0, 2, -0.0, -0.0, -0.0, -0.0, 4, -0.0, 1, 1, -0.0)
        .expect("negative-zero numeric grade");
    assert_eq!(positive, negative);
    assert_eq!(hash_of(&positive), hash_of(&negative));
    for value in [
        negative.grid_spacing(),
        negative.ball_size(),
        negative.shading(),
        negative.scatter(),
        negative.scatter_motion(),
        negative.displace(),
        negative.twist_angle(),
        negative.rotation(),
    ] {
        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
    }
}

#[test]
fn hash_changes_for_all_twelve_controls_including_visually_neutral_edits() {
    let default = Args::default();
    let base = default.grade();
    let edits: Vec<(&str, Args)> = vec![
        ("grid_spacing", Args { grid_spacing: 6.0, ..default }),
        ("ball_size", Args { ball_size: 90.0, ..default }),
        ("coloring", Args { coloring: 1, ..default }),
        ("shading", Args { shading: -50.0, ..default }),
        ("scatter", Args { scatter: 5.0, ..default }),
        ("scatter_motion", Args { scatter_motion: 10.0, ..default }),
        ("displace", Args { displace: 5.0, ..default }),
        (
            "displace_property",
            Args { displace_property: 5, ..default },
        ),
        ("twist_angle", Args { twist_angle: 10.0, ..default }),
        ("twist_property", Args { twist_property: 2, ..default }),
        ("rotation_axis", Args { rotation_axis: 2, ..default }),
        ("rotation", Args { rotation: 10.0, ..default }),
    ];
    assert_eq!(edits.len(), 12);
    let mut seen = HashSet::new();
    assert!(seen.insert(hash_of(&base)));
    for (field, args) in edits {
        let changed = args.grade();
        assert_ne!(changed, base, "{field} must affect grade equality");
        assert!(
            seen.insert(hash_of(&changed)),
            "{field} must affect the content hash"
        );
    }

    let input = uniform(5, 5, [1.0, 0.0, 0.0, 1.0]);
    let transparent = uniform(4, 4, [0.2, 0.4, 0.6, 0.0]);

    // scatter_motion is neutral while scatter is zero...
    let still_a = render(
        5,
        5,
        &input,
        Args { scatter: 0.0, scatter_motion: 0.0, ..default },
    );
    let still_b = render(
        5,
        5,
        &input,
        Args { scatter: 0.0, scatter_motion: 77.0, ..default },
    );
    assert_eq!(still_a, still_b);
    assert_ne!(
        hash_of(&Args { scatter_motion: 77.0, ..default }.grade()),
        hash_of(&base)
    );

    // ...displace_property is neutral while displace is zero...
    let neutral_a = render(
        5,
        5,
        &input,
        Args { displace: 0.0, displace_property: 4, ..default },
    );
    let neutral_b = render(
        5,
        5,
        &input,
        Args { displace: 0.0, displace_property: 8, ..default },
    );
    assert_eq!(neutral_a, neutral_b);
    assert_ne!(
        hash_of(&Args { displace_property: 8, ..default }.grade()),
        hash_of(&base)
    );

    // ...rotation_axis is neutral while rotation is zero...
    let neutral_a = render(
        5,
        5,
        &input,
        Args { rotation: 0.0, rotation_axis: 1, ..default },
    );
    let neutral_b = render(
        5,
        5,
        &input,
        Args { rotation: 0.0, rotation_axis: 9, ..default },
    );
    assert_eq!(neutral_a, neutral_b);
    assert_ne!(
        hash_of(&Args { rotation_axis: 9, ..default }.grade()),
        hash_of(&base)
    );

    // ...twist_angle is neutral when the default driver q is zero (single centered cell).
    let twist_centered = uniform(5, 5, [0.5, 0.3, 0.2, 1.0]);
    let twist_a = render(5, 5, &twist_centered, Args { twist_angle: 0.0, ..default });
    let twist_b = render(5, 5, &twist_centered, Args { twist_angle: 45.0, ..default });
    let twist_c = render(
        5,
        5,
        &twist_centered,
        Args { twist_angle: -30.0, ..default },
    );
    assert_eq!(twist_a, twist_b);
    assert_eq!(twist_a, twist_c);
    assert_ne!(
        hash_of(&Args { twist_angle: 45.0, ..default }.grade()),
        hash_of(&base)
    );

    // ...twist_property is neutral while twist_angle is zero...
    let neutral_a = render(
        5,
        5,
        &input,
        Args { twist_angle: 0.0, twist_property: 1, ..default },
    );
    let neutral_b = render(
        5,
        5,
        &input,
        Args { twist_angle: 0.0, twist_property: 12, ..default },
    );
    assert_eq!(neutral_a, neutral_b);
    assert_ne!(
        hash_of(&Args { twist_property: 12, ..default }.grade()),
        hash_of(&base)
    );

    // ...and hidden-color fields remain in the identity when the frame is blank.
    for (a, b) in [
        (
            Args { ball_size: 0.0, coloring: 1, ..default },
            Args { ball_size: 0.0, coloring: 3, ..default },
        ),
        (
            Args { ball_size: 0.0, grid_spacing: 5.0, ..default },
            Args { ball_size: 0.0, grid_spacing: 12.0, ..default },
        ),
        (
            Args { shading: -100.0, ..default },
            Args { shading: 100.0, ..default },
        ),
        (
            Args { ball_size: 100.0, ..default },
            Args { ball_size: 150.0, ..default },
        ),
    ] {
        assert_eq!(render(4, 4, &transparent, a), vec![[0.0_f32; 4]; 16]);
        assert_eq!(render(4, 4, &transparent, b), vec![[0.0_f32; 4]; 16]);
        assert_eq!(render(4, 4, &transparent, a), render(4, 4, &transparent, b));
        assert_ne!(hash_of(&a.grade()), hash_of(&b.grade()));
    }
}

#[test]
fn empty_extents_are_noops_and_bad_buffers_are_rejected() {
    let grade = Args::default().grade();
    assert_eq!(ball_action_frame_f32(&[], &mut [], 0, 9, &grade), Ok(false));
    assert_eq!(ball_action_frame_f32(&[], &mut [], 9, 0, &grade), Ok(false));
    assert_eq!(ball_action_frame_f32(&[], &mut [], 0, 0, &grade), Ok(false));

    let input = uniform(4, 4, [1.0, 0.0, 0.0, 1.0]);
    let mut output = vec![[0.0_f32; 4]; 15];
    assert_eq!(
        ball_action_frame_f32(&input, &mut output, 4, 4, &grade),
        Err(BallActionError::InvalidPixelBuffer)
    );
    let mut short_input = input.clone();
    short_input.pop();
    let mut output = vec![[0.0_f32; 4]; 16];
    assert_eq!(
        ball_action_frame_f32(&short_input, &mut output, 4, 4, &grade),
        Err(BallActionError::InvalidPixelBuffer)
    );
    assert_eq!(
        ball_action_frame_f32(&input, &mut output, 4, 4, &grade),
        Ok(true)
    );
}

#[test]
fn checked_extents_reject_mathematical_overflow_before_allocation_or_painting() {
    assert_eq!(frame_pixel_count(0, u32::MAX as usize), Ok(0));
    assert_eq!(frame_pixel_count(1, 0), Ok(0));
    assert_eq!(
        frame_pixel_count(1, u32::MAX as usize),
        Ok(u32::MAX as usize)
    );
    assert_eq!(
        frame_pixel_count(2, u32::MAX as usize),
        Err(BallActionError::ExtentOverflow)
    );
    assert_eq!(
        frame_pixel_count((u32::MAX as usize).saturating_add(1), 1),
        Err(BallActionError::ExtentOverflow)
    );
    if usize::BITS > 32 {
        assert_eq!(
            frame_pixel_count(usize::MAX, 2),
            Err(BallActionError::ExtentOverflow)
        );
        let grade = Args::default().grade();
        assert_eq!(
            ball_action_frame_f32(&[], &mut [], usize::MAX, 2, &grade),
            Err(BallActionError::ExtentOverflow)
        );
        assert_eq!(
            ball_action_frame_f32(&[], &mut [], 1 << 32, 1, &grade),
            Err(BallActionError::ExtentOverflow)
        );
    }
    assert_eq!(
        BallActionError::ExtentOverflow.to_string(),
        "ball action frame extent overflows the addressable range"
    );
    assert_eq!(
        BallActionError::AllocationFailed.to_string(),
        "ball action could not allocate its cell-mean table"
    );
}

#[test]
fn column_ranges_own_pixel_centers_in_half_open_intervals() {
    assert_eq!(cell_range(0, 5.0, 13), (0, 5));
    assert_eq!(cell_range(1, 5.0, 13), (5, 10));
    assert_eq!(cell_range(2, 5.0, 13), (10, 13));
    assert_eq!(cell_range(3, 5.0, 13), (13, 13));
    // Fractional pitch: centers 0.5,1.5 | 2.5,3.5,4.5 | 5.5.
    assert_eq!(cell_range(0, 2.5, 6), (0, 2));
    assert_eq!(cell_range(1, 2.5, 6), (2, 5));
    assert_eq!(cell_range(2, 2.5, 6), (5, 6));
    // Zero authored spacing uses the 1px pitch.
    for index in 0..6 {
        assert_eq!(cell_range(index, 1.0, 6), (index, index + 1));
    }
    // Every pixel center must be owned by exactly one cell for any pitch.
    for limit in [1_usize, 2, 3, 5, 13, 31] {
        for pitch in [1.0, 1.3, 2.5, 5.0, 7.25, 50.0] {
            let columns = ((limit as f64) / pitch).ceil() as usize;
            let mut owned = vec![0_u8; limit];
            for i in 0..columns {
                let (x0, x1) = cell_range(i, pitch, limit);
                assert!(x0 <= x1 && x1 <= limit);
                for slot in &mut owned[x0..x1] {
                    *slot += 1;
                }
            }
            assert!(
                owned.iter().all(|&count| count == 1),
                "pitch {pitch}, limit {limit}"
            );
        }
    }
}

#[test]
fn zero_grid_spacing_is_a_one_pixel_grid_covering_every_pixel() {
    let args = Args {
        grid_spacing: 0.0,
        ball_size: 200.0,
        shading: 0.0,
        ..Args::default()
    };
    let input = uniform(4, 4, [1.0, 0.25, 0.5, 1.0]);
    let output = render(4, 4, &input, args);
    for pixel in &output {
        close(f64::from(pixel[0]), 1.0, 1e-6, "red");
        close(f64::from(pixel[1]), 0.25, 1e-6, "green");
        close(f64::from(pixel[2]), 0.5, 1e-6, "blue");
        assert_eq!(pixel[3], 1.0);
    }
}

#[test]
fn ball_size_zero_is_transparent_and_huge_ball_size_covers_the_frame() {
    let input = pattern(8, 6);
    for coloring in 1..=3 {
        let output = render(8, 6, &input, Args { ball_size: 0.0, coloring, ..unlit() });
        assert!(output.iter().all(|&pixel| pixel == [0.0, 0.0, 0.0, 0.0]));
    }
    let solid = uniform(8, 6, [0.25, 0.5, 0.75, 1.0]);
    let output = render(
        8,
        6,
        &solid,
        Args { ball_size: 2000.0, shading: 0.0, ..Args::default() },
    );
    for pixel in &output {
        close(f64::from(pixel[0]), 0.25, 1e-6, "r");
        close(f64::from(pixel[1]), 0.5, 1e-6, "g");
        close(f64::from(pixel[2]), 0.75, 1e-6, "b");
        close(f64::from(pixel[3]), 1.0, 1e-6, "a");
    }
}

#[test]
fn fractional_pitch_uses_nominal_anchors_and_clips_balls_at_frame_edges() {
    let args = Args {
        grid_spacing: 2.5,
        ball_size: 100.0,
        shading: 0.0,
        coloring: 1,
        ..Args::default()
    };
    let input = uniform(6, 6, [0.25, 0.5, 0.75, 1.0]);
    let output = render(6, 6, &input, args);
    // Columns are 3; nominal anchors are (i + 0.5) * 2.5 = 1.25, 3.75, 6.25.
    // The last anchor lies outside the 6px frame and clips into it.
    let radius = 2.5 * 100.0 / 200.0;
    let centers: Vec<(f64, f64)> = [1.25_f64, 3.75, 6.25]
        .iter()
        .flat_map(|&x| [1.25_f64, 3.75, 6.25].into_iter().map(move |y| (x, y)))
        .collect();
    let expected = overlay_alpha(&centers, radius, 6, 6);
    assert_alpha_equals(&output, &expected, "fractional pitch");
    for (pixel, alpha) in output.iter().zip(&expected) {
        if *alpha > 0.0 {
            close(f64::from(pixel[0]), 0.25, 1e-5, "red");
            close(f64::from(pixel[1]), 0.5, 1e-5, "green");
            close(f64::from(pixel[2]), 0.75, 1e-5, "blue");
        } else {
            assert_eq!(pixel.map(f32::to_bits), [0; 4]);
        }
    }
    assert!(expected[0] > 0.0 && expected[5] > 0.0);
}

#[test]
fn coloring_crisp_balanced_and_smooth_match_hand_computed_two_by_two_cell() {
    let input = vec![
        [0.2_f32, 0.4, 0.6, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 1.0],
    ];
    // Default 5px pitch gives one cell covering the 2x2 frame; anchor (2.5,2.5),
    // radius 5*100/200 = 2.5. Hits per pixel: 3, 12, 12, 16.
    let alphas = [3.0 / 16.0, 0.75, 0.75, 1.0];
    let crisp = [
        [0.2, 0.4, 0.6],
        [0.2, 0.4, 0.6],
        [0.2, 0.4, 0.6],
        [0.2, 0.4, 0.6],
    ];
    let balanced = [
        [0.2, 0.4, 0.6],
        [0.28, 0.36, 0.54],
        [0.18, 0.46, 0.54],
        [0.252, 0.414, 0.496],
    ];
    let smooth = [
        [0.2875, 0.416069174, 0.425],
        [0.363, 0.3535, 0.399],
        [0.238, 0.4785, 0.399],
        [0.308, 0.406, 0.384],
    ];
    for (coloring, expected) in [(1_u8, crisp), (2_u8, balanced), (3_u8, smooth)] {
        let output = render(
            2,
            2,
            &input,
            Args { shading: 0.0, coloring, ..Args::default() },
        );
        for index in 0..4 {
            for channel in 0..3 {
                close(
                    f64::from(output[index][channel]),
                    expected[index][channel],
                    2e-5,
                    &format!("coloring {coloring} pixel {index} channel {channel}"),
                );
            }
            close(
                f64::from(output[index][3]),
                alphas[index],
                1e-6,
                "coverage alpha",
            );
        }
    }
}

#[test]
fn premultiplication_hides_transparent_rgb_and_filters_in_premultiplied_space() {
    assert_eq!(premultiplied_f64([0.8, 0.6, 0.4, 0.0]), Some([0.0; 4]));
    assert_eq!(
        premultiplied_f64([1.0, 0.5, 0.25, 0.5]),
        Some([0.5, 0.25, 0.125, 0.5])
    );
    assert_eq!(
        premultiplied_f64([1.0, 0.5, 0.25, 2.0]),
        Some([1.0, 0.5, 0.25, 1.0]),
        "alpha is clamped to one before premultiplying"
    );
    assert_eq!(premultiplied_f64([1.0, 0.5, 0.25, -0.5]), Some([0.0; 4]));
    assert_eq!(premultiplied_f64([f32::NAN, 0.0, 0.0, 1.0]), None);
    assert_eq!(premultiplied_f64([0.0, 0.0, 0.0, f32::INFINITY]), None);

    // Pixel (0,0) contains hidden white; the rest is opaque black. A straight
    // average would leak white; premultiplied filtering keeps RGB zero.
    let input = vec![
        [0.9_f32, 0.9, 0.9, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let output = render(
        2,
        2,
        &input,
        Args {
            grid_spacing: 2.0,
            ball_size: 200.0,
            shading: 0.0,
            coloring: 2,
            ..Args::default()
        },
    );
    for pixel in &output {
        for &channel in &pixel[..3] {
            close(f64::from(channel), 0.0, 1e-6, "hidden RGB must not leak");
        }
    }
    // Bilinear alpha at pixel (0,0): 0.1875 + 0.1875 + 0.0625 = 0.4375.
    close(
        f64::from(output[0][3]),
        0.4375,
        1e-5,
        "filtered alpha at (0,0)",
    );
    close(
        f64::from(output[3][3]),
        0.9375,
        1e-5,
        "filtered alpha at (1,1)",
    );
    // Pixels (1,0) and (0,1) sit at the midpoint of a transparent and an
    // opaque texel in each axis: 0.5625 + 0.25 with the third opaque tap.
    close(
        f64::from(output[1][3]),
        0.8125,
        1e-5,
        "filtered alpha at (1,0)",
    );
    close(
        f64::from(output[2][3]),
        0.8125,
        1e-5,
        "filtered alpha at (0,1)",
    );
}

#[test]
fn hdr_negative_rgb_is_preserved_and_finalize_divides_by_alpha() {
    let input = uniform(2, 2, [-2.0, 3.0, 0.5, 0.5]);
    let output = render(
        2,
        2,
        &input,
        Args {
            grid_spacing: 2.0,
            ball_size: 200.0,
            shading: 0.0,
            ..Args::default()
        },
    );
    for pixel in &output {
        close(f64::from(pixel[0]), -2.0, 1e-6, "negative red straight");
        close(f64::from(pixel[1]), 3.0, 1e-6, "hdr green straight");
        close(f64::from(pixel[2]), 0.5, 1e-6, "blue straight");
        close(f64::from(pixel[3]), 0.5, 1e-6, "alpha straight");
    }
}

#[test]
fn transparent_and_clamped_alpha_inputs_produce_canonical_results() {
    let hidden = uniform(4, 4, [0.9, -0.7, 0.3, 0.0]);
    for args in [
        unlit(),
        Args { coloring: 1, ..unlit() },
        Args { coloring: 3, ..unlit() },
        Args {
            scatter: 10.0,
            scatter_motion: 33.0,
            displace: 7.0,
            shading: 60.0,
            ..Args::default()
        },
    ] {
        let output = render(4, 4, &hidden, args);
        for pixel in &output {
            assert_eq!(
                pixel.map(f32::to_bits),
                [0; 4],
                "transparent output must be canonical +0"
            );
        }
    }

    let opaque = uniform(2, 2, [0.4, 0.5, 0.6, 2.0]);
    let output = render(
        2,
        2,
        &opaque,
        Args {
            grid_spacing: 2.0,
            ball_size: 200.0,
            shading: 0.0,
            ..Args::default()
        },
    );
    for pixel in &output {
        close(f64::from(pixel[0]), 0.4, 1e-6, "red");
        close(f64::from(pixel[1]), 0.5, 1e-6, "green");
        close(f64::from(pixel[2]), 0.6, 1e-6, "blue");
        close(f64::from(pixel[3]), 1.0, 1e-6, "alpha clamped to one");
    }
}

#[test]
fn nonfinite_source_and_output_overflow_return_controlled_errors() {
    let grade = Args::default().grade();
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let input = uniform(2, 2, [0.5, 0.5, 0.5, 1.0]);
        let mut output = vec![[0.0_f32; 4]; 4];
        let mut bad_input = input.clone();
        bad_input[0][1] = bad;
        assert_eq!(
            ball_action_frame_f32(&bad_input, &mut output, 2, 2, &grade),
            Err(BallActionError::NonFiniteInput)
        );
        let mut bad_alpha = input.clone();
        bad_alpha[0][3] = bad;
        assert_eq!(
            ball_action_frame_f32(&bad_alpha, &mut output, 2, 2, &grade),
            Err(BallActionError::NonFiniteInput)
        );
    }
    // A finite f32::MAX red source with full shading overflows the f32 result.
    let huge = uniform(2, 2, [f32::MAX, 0.0, 0.0, 1.0]);
    let bright = Args { shading: 100.0, ..unlit() };
    let mut output = vec![[0.0_f32; 4]; 4];
    assert_eq!(
        ball_action_frame_f32(&huge, &mut output, 2, 2, &bright.grade()),
        Err(BallActionError::NonFiniteOutput)
    );
    assert_eq!(
        BallActionError::NonFiniteOutput.to_string(),
        "ball action computation overflowed to a non-finite value"
    );
}

#[test]
fn scatter_uses_seeded_angle_radius_hashes_and_motion_rotation() {
    // 48x48 with a 50px pitch is one cell anchored at (25,25); radius is 25.
    let input = uniform(48, 48, [0.5, 0.25, 0.75, 1.0]);
    let base = Args {
        grid_spacing: 50.0,
        ball_size: 100.0,
        shading: 0.0,
        coloring: 1,
        ..Args::default()
    };
    assert_eq!(
        noise_hash(0, 0, BALL_ACTION_SALT_SCATTER_ANGLE),
        0x1A3C_42FC
    );
    assert_eq!(
        noise_hash(0, 0, BALL_ACTION_SALT_SCATTER_RADIUS),
        0x5557_6D84
    );
    let u_angle = f64::from(0x1A3C_42FC_u32 >> 8) / 16_777_216.0;
    let u_radius = f64::from(0x5557_6D84_u32 >> 8) / 16_777_216.0;
    assert!(u_angle > 0.0 && u_angle < 1.0);
    let theta = TAU * u_angle;
    let rho = 8.0 * u_radius.sqrt();
    let center = (25.0 + rho * theta.cos(), 25.0 + rho * theta.sin());
    close(center.0, 28.694076423501775, 1e-9, "scatter center x");
    close(center.1, 27.77293637085857, 1e-9, "scatter center y");

    let output = render(48, 48, &input, Args { scatter: 8.0, ..base });
    let expected = overlay_alpha(&[(center.0, center.1)], 25.0, 48, 48);
    assert_alpha_equals(&output, &expected, "scatter 8 motion 0");
    for (index, pixel) in output.iter().enumerate() {
        if expected[index] > 0.0 {
            close(f64::from(pixel[0]), 0.5, 1e-6, "red");
            close(f64::from(pixel[1]), 0.25, 1e-6, "green");
            close(f64::from(pixel[2]), 0.75, 1e-6, "blue");
        }
    }

    // +90 degrees maps the offset (dx,dy) to (-dy,dx).
    let rotated = (25.0 - (center.1 - 25.0), 25.0 + (center.0 - 25.0));
    let motion_90 = render(
        48,
        48,
        &input,
        Args { scatter: 8.0, scatter_motion: 90.0, ..base },
    );
    let expected_90 = overlay_alpha(&[rotated], 25.0, 48, 48);
    assert_alpha_equals(&motion_90, &expected_90, "scatter 8 motion 90");
    assert_ne!(output, motion_90);

    // Motion is modulo 360 and a negative scatter is a half-turn.
    for equivalent in [90.0 + 360.0 * 1_000_000.0, -270.0, 90.0 - 360.0 * 25.0] {
        let output = render(
            48,
            48,
            &input,
            Args { scatter: 8.0, scatter_motion: equivalent, ..base },
        );
        assert_eq!(output, motion_90, "motion {equivalent} equals 90 degrees");
    }
    let negative = render(48, 48, &input, Args { scatter: -8.0, ..base });
    let half_turn = render(
        48,
        48,
        &input,
        Args { scatter: 8.0, scatter_motion: 180.0, ..base },
    );
    assert_eq!(negative, half_turn);
    assert_ne!(negative, output);

    // Zero scatter ignores motion; nonzero scatter ignores... nothing.
    let still = render(
        48,
        48,
        &input,
        Args { scatter: 0.0, scatter_motion: 0.0, ..base },
    );
    let still_rotated = render(
        48,
        48,
        &input,
        Args { scatter: 0.0, scatter_motion: 137.0, ..base },
    );
    assert_eq!(still, still_rotated);
    assert_ne!(still, output);
    // An angle at 360 degrees is the same as no motion at all.
    let full_turn = render(
        48,
        48,
        &input,
        Args { scatter: 8.0, scatter_motion: 360.0, ..base },
    );
    assert_eq!(full_turn, output);
}

#[test]
fn displace_property_scalar_handles_all_nine_drivers_and_clamping() {
    let mean = [0.5_f32, 0.25, 0.0, 0.5];
    let scalar = |code: u8| {
        displace_property_scalar(
            BallActionDisplaceProperty::from_code(code).expect("displace code"),
            mean,
            10.0,
            20.0,
            100.0,
            200.0,
        )
    };
    close(scalar(1), 0.5, 1e-12, "red");
    close(scalar(2), 0.25, 1e-12, "green");
    close(scalar(3), 0.0, 1e-12, "blue");
    close(scalar(4), 0.2851, 1e-12, "brightness luma");
    close(scalar(5), 0.5, 1e-12, "alpha");
    close(scalar(6), 1.0 / 12.0, 1e-12, "hue of red-orange");
    close(scalar(7), 1.0, 1e-12, "saturation");
    close(scalar(8), 0.1, 1e-12, "horizontal position");
    close(scalar(9), 0.1, 1e-12, "vertical position");

    // HDR premultiplied means clamp channels, luma and HSV straight colors.
    let hdr = [1.5_f32, -0.5, 0.25, 0.5];
    let code_scalar = |code: u8| {
        displace_property_scalar(
            BallActionDisplaceProperty::from_code(code).expect("displace code"),
            hdr,
            0.0,
            0.0,
            1.0,
            1.0,
        )
    };
    close(code_scalar(1), 1.0, 1e-12, "clamped red");
    close(code_scalar(2), 0.0, 1e-12, "clamped green");
    close(code_scalar(3), 0.25, 1e-12, "blue in range");
    close(code_scalar(4), 0.0, 1e-12, "clamped luma");
    close(code_scalar(6), 11.0 / 12.0, 1e-12, "clamped hue");
    close(code_scalar(7), 1.0, 1e-12, "clamped saturation");

    // Achromatic and transparent means have zero hue/saturation.
    let gray = [0.3_f32, 0.3, 0.3, 0.5];
    let gray_hsv = hsv_hue_saturation(gray);
    close(gray_hsv.0, 0.0, 1e-12, "gray hue");
    close(gray_hsv.1, 0.0, 1e-12, "gray saturation");
    let transparent = hsv_hue_saturation([0.4, 0.3, 0.2, 0.0]);
    close(transparent.0, 0.0, 1e-12, "transparent hue");
    close(transparent.1, 0.0, 1e-12, "transparent saturation");
    let pure_blue = hsv_hue_saturation([0.0, 0.0, 0.4, 0.5]);
    close(pure_blue.0, 4.0 / 6.0, 1e-12, "blue hue");
    close(pure_blue.1, 1.0, 1e-12, "blue saturation");
    let pure_green = hsv_hue_saturation([0.0, 0.4, 0.0, 0.5]);
    close(pure_green.0, 2.0 / 6.0, 1e-12, "green hue");
}

#[test]
fn displace_moves_each_ball_radially_from_its_anchor() {
    // 8x4 frame, pitch 4: anchors (2,2) and (6,2), radius 2.
    let mut input = Vec::new();
    for _y in 0..4 {
        for x in 0..8 {
            if x < 4 {
                input.push([1.0_f32, 1.0, 1.0, 1.0]);
            } else {
                input.push([0.25_f32, 0.25, 0.25, 1.0]);
            }
        }
    }
    let base = Args {
        grid_spacing: 4.0,
        ball_size: 100.0,
        shading: 0.0,
        coloring: 1,
        displace: 4.0,
        displace_property: 4,
        ..Args::default()
    };

    // No displacement: two tangent disks at the anchors.
    let undisplaced = render(8, 4, &input, Args { displace: 0.0, ..base });
    let anchors = overlay_alpha(&[(2.0, 2.0), (6.0, 2.0)], 2.0, 8, 4);
    assert_alpha_equals(&undisplaced, &anchors, "undisplaced");

    // Brightness 1 moves the left ball 4px left (off frame); brightness 0.25
    // moves the right ball 4*(2*.25-1) = -2px along +x, to (4,2).
    let displaced = render(8, 4, &input, base);
    let shifted = overlay_alpha(&[(4.0, 2.0)], 2.0, 8, 4);
    assert_alpha_equals(&displaced, &shifted, "displaced");
    for (index, pixel) in displaced.iter().enumerate() {
        if shifted[index] > 0.0 {
            close(f64::from(pixel[0]), 0.25, 1e-6, "sampled from its own cell");
            close(f64::from(pixel[1]), 0.25, 1e-6, "green");
            close(f64::from(pixel[2]), 0.25, 1e-6, "blue");
        } else {
            assert_eq!(
                pixel.map(f32::to_bits),
                [0; 4],
                "pixel {index} must be canonical transparent"
            );
        }
    }
    assert_ne!(displaced, undisplaced);

    // Alpha as the property: both cells are opaque, amount = +4, so both
    // balls move away from the frame center and neither can hit a pixel.
    let alpha_driven = render(8, 4, &input, Args { displace_property: 5, ..base });
    assert!(alpha_driven.iter().all(|&p| p == [0.0, 0.0, 0.0, 0.0]));
    assert_ne!(alpha_driven, displaced);

    // Negative amplitude flips the radial direction.
    let negative = render(8, 4, &input, Args { displace: -4.0, ..base });
    let mirrored = overlay_alpha(&[(6.0, 2.0), (8.0, 2.0)], 2.0, 8, 4);
    assert_alpha_equals(&negative, &mirrored, "negative displacement");
}

#[test]
fn relief_shading_is_neutral_at_zero_and_signed_with_the_light() {
    let input = uniform(16, 16, [0.5, 0.5, 0.5, 1.0]);
    let base = Args {
        grid_spacing: 16.0,
        ball_size: 100.0,
        coloring: 2,
        ..Args::default()
    };
    let radius = 16.0 * 100.0 / 200.0;
    let cover = overlay_alpha(&[(8.0, 8.0)], radius, 16, 16);
    let unlit = render(16, 16, &input, Args { shading: 0.0, ..base });
    for (index, pixel) in unlit.iter().enumerate() {
        close(
            f64::from(pixel[3]),
            cover[index],
            1e-5,
            "alpha is independent of shading",
        );
        if cover[index] > 0.0 {
            close(f64::from(pixel[0]), 0.5, 1e-6, "neutral shade red");
        }
    }

    let bright = render(16, 16, &input, Args { shading: 100.0, ..base });
    let dark = render(16, 16, &input, Args { shading: -100.0, ..base });
    let upper_left = 5 * 16 + 5;
    let lower_right = 10 * 16 + 10;
    let luminance = |output: &[[f32; 4]], index: usize| f64::from(output[index][0]);
    assert!(
        luminance(&bright, upper_left) > luminance(&bright, lower_right),
        "+100 relief is brighter toward the upper-left light"
    );
    assert!(
        luminance(&dark, upper_left) < luminance(&dark, lower_right),
        "-100 relief inverts the light direction"
    );
    assert_ne!(bright, unlit);
    assert_ne!(dark, unlit);
    for shifts in [&bright, &dark] {
        for (index, pixel) in shifts.iter().enumerate() {
            close(
                f64::from(pixel[3]),
                cover[index],
                1e-5,
                "shading never moves the silhouette",
            );
        }
    }
}

#[test]
fn twist_driver_matches_all_thirteen_properties_on_a_three_by_three_grid() {
    let red: [[f32; 3]; 3] = [[0.2, 0.4, 0.6], [0.1, 0.5, 0.9], [0.3, 0.7, 1.0]];
    let mut means = Vec::new();
    for row in red {
        for value in row {
            means.push([value, 0.0, 0.0, 1.0]);
        }
    }
    let luma = |i: usize, j: usize| 0.2126 * f64::from(red[j][i]);
    let expected = |code: u8, i: usize, j: usize| -> f64 {
        let x = (i as f64 + 0.5) / 3.0;
        let y = (j as f64 + 0.5) / 3.0;
        let value = f64::from(red[j][i]);
        match code {
            1 => 2.0 * x - 1.0,
            2 => 2.0 * y - 1.0,
            3 => {
                ((i as f64 + 0.5 - 1.5).powi(2) + (j as f64 + 0.5 - 1.5).powi(2)).sqrt()
                    / (1.5_f64.powi(2) + 1.5_f64.powi(2)).sqrt()
            }
            4 => 2.0 * luma(i, j) - 1.0,
            5 => 2.0 * value - 1.0,
            6 | 7 => -1.0,
            8 => 1.0,
            9 => -1.0,
            10 => 1.0,
            11 => {
                let current = luma(i, j);
                let right = if i + 1 < 3 { luma(i + 1, j) } else { current };
                let left = if i > 0 { luma(i - 1, j) } else { current };
                (right - left).clamp(-1.0, 1.0)
            }
            12 => {
                let current = luma(i, j);
                let below = if j + 1 < 3 { luma(i, j + 1) } else { current };
                let above = if j > 0 { luma(i, j - 1) } else { current };
                (below - above).clamp(-1.0, 1.0)
            }
            13 => {
                let hash = noise_hash(i as u32, j as u32, BALL_ACTION_SALT_JITTER);
                2.0 * (f64::from(hash >> 8) / 16_777_216.0) - 1.0
            }
            _ => unreachable!("only 13 twist property codes exist"),
        }
    };
    for code in 1..=13_u8 {
        let property = BallActionTwistProperty::from_code(code).expect("twist property");
        for j in 0..3 {
            for i in 0..3 {
                let q = twist_driver(
                    property,
                    &means,
                    3,
                    3,
                    i,
                    j,
                    means[j * 3 + i],
                    i as f64 + 0.5,
                    j as f64 + 0.5,
                    1.0,
                    3,
                    3,
                );
                close(
                    q,
                    expected(code, i, j),
                    1e-12,
                    &format!("driver {code} at ({i},{j})"),
                );
            }
        }
    }
    // Explicitly pin the jitter and gradient seeds.
    close(
        expected(13, 0, 0),
        0.8521394729614258,
        1e-12,
        "jitter (0,0)",
    );
    close(
        expected(13, 1, 0),
        0.32853758335113525,
        1e-12,
        "jitter (1,0)",
    );
    close(
        expected(11, 1, 1),
        0.17008,
        1e-6,
        "horizontal gradient center",
    );
    close(expected(12, 1, 0), 0.02126, 1e-6, "vertical gradient top");
    close(
        expected(4, 0, 0),
        -0.91496,
        1e-6,
        "brightness driver top-left",
    );
}

#[test]
fn twist_and_rotation_reorient_texture_without_changing_the_silhouette() {
    // Two cells across and two rows, anchors at x=2/6 and y=2/6.
    let input = pattern(8, 8);
    let base = Args {
        grid_spacing: 4.0,
        ball_size: 100.0,
        shading: 0.0,
        coloring: 2,
        ..Args::default()
    };
    let neutral = render(8, 8, &input, base);

    // twist_angle is neutral when it is zero, for every property.
    for property in 1..=13 {
        let output = render(
            8,
            8,
            &input,
            Args { twist_angle: 0.0, twist_property: property, ..base },
        );
        assert_eq!(output, neutral, "twist property {property} at angle 0");
    }
    // rotation_axis is neutral when rotation is zero, for every axis.
    for axis in 1..=9 {
        let output = render(
            8,
            8,
            &input,
            Args { rotation: 0.0, rotation_axis: axis, ..base },
        );
        assert_eq!(output, neutral, "rotation axis {axis} at angle 0");
    }
    // Rotation rotates the texture: different axes at 180deg differ.
    let mut rotated = HashSet::new();
    for axis in 1..=9 {
        let output = render(
            8,
            8,
            &input,
            Args { rotation: 180.0, rotation_axis: axis, ..base },
        );
        assert_ne!(output, neutral, "axis {axis} at 180deg");
        rotated.insert(output.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>());
    }
    assert_eq!(rotated.len(), 9, "the nine rotation axes must be distinct");
    // Angles are modulo 360 and negative angles are equivalent.
    let r90 = render(
        8,
        8,
        &input,
        Args { rotation: 90.0, rotation_axis: 3, ..base },
    );
    let r270 = render(
        8,
        8,
        &input,
        Args { rotation: -90.0, rotation_axis: 3, ..base },
    );
    let r90_big = render(
        8,
        8,
        &input,
        Args {
            rotation: 90.0 + 360.0 * 1_000_000.0,
            rotation_axis: 3,
            ..base
        },
    );
    assert_eq!(r90, r90_big);
    let r270_expected = render(
        8,
        8,
        &input,
        Args { rotation: 270.0, rotation_axis: 3, ..base },
    );
    assert_eq!(r270, r270_expected);
    assert_ne!(r90, r270);

    // Twist rotates the texture using its per-cell driver.
    let twisted = render(8, 8, &input, Args { twist_angle: 120.0, ..base });
    assert_ne!(twisted, neutral);
    let twisted_equivalent = render(
        8,
        8,
        &input,
        Args { twist_angle: 120.0 + 360.0 * 1_000_000.0, ..base },
    );
    assert_eq!(
        twisted, twisted_equivalent,
        "twist angle is reduced modulo 360"
    );
    let twist_negative = render(8, 8, &input, Args { twist_angle: -120.0, ..base });
    // The quarter-cell drivers scale the angle by q = +/-0.5 before the
    // modulo, so 360-degree wrapping must add an angle divisible by 720.
    let twist_negative_equivalent = render(
        8,
        8,
        &input,
        Args { twist_angle: -120.0 + 360.0 * 1_000_000.0, ..base },
    );
    assert_eq!(
        twist_negative, twist_negative_equivalent,
        "negative twist wraps modulo 360"
    );
    assert_ne!(twisted, twist_negative);
    // Every twist property at a nonzero angle yields a finite result. We only
    // require that the default (horizontal position) differs from rotation's
    // plain result here; individual drivers are pinned by the unit test above.
    // The silhouette is the disc coverage: with an opaque source the alpha
    // channel equals coverage and must survive every twist driver untouched.
    let opaque_input: Vec<[f32; 4]> = input.iter().map(|p| [p[0], p[1], p[2], 1.0]).collect();
    let opaque_neutral = render(8, 8, &opaque_input, base);
    for property in 1..=13 {
        let output = render(
            8,
            8,
            &opaque_input,
            Args {
                twist_angle: 75.0,
                twist_property: property,
                ..base
            },
        );
        assert!(output.iter().all(|p| p.iter().all(|v| v.is_finite())));
        for (index, pixel) in output.iter().enumerate() {
            close(
                f64::from(pixel[3]),
                f64::from(opaque_neutral[index][3]),
                1e-6,
                "silhouette alpha",
            );
        }
    }
}

#[test]
fn rotation_matrix_rotates_basis_vectors_about_all_nine_axes() {
    // Right-handed +90 about Z maps X->Y, Y->-X.
    let z90 = rotation_matrix([0.0, 0.0, 1.0], 90.0);
    assert_vector_close(apply(z90, [1.0, 0.0, 0.0]), [0.0, 1.0, 0.0], "Z90 X");
    assert_vector_close(apply(z90, [0.0, 1.0, 0.0]), [-1.0, 0.0, 0.0], "Z90 Y");
    assert_vector_close(apply(z90, [0.0, 0.0, 1.0]), [0.0, 0.0, 1.0], "Z90 Z");
    // +90 about X maps Y->Z, Z->-Y; +90 about Y maps Z->X, X->-Z.
    let x90 = rotation_matrix(axis_vector(BallActionRotationAxis::XAxis), 90.0);
    assert_vector_close(apply(x90, [0.0, 1.0, 0.0]), [0.0, 0.0, 1.0], "X90 Y");
    assert_vector_close(apply(x90, [0.0, 0.0, 1.0]), [0.0, -1.0, 0.0], "X90 Z");
    let y90 = rotation_matrix(axis_vector(BallActionRotationAxis::YAxis), 90.0);
    assert_vector_close(apply(y90, [0.0, 0.0, 1.0]), [1.0, 0.0, 0.0], "Y90 Z");
    assert_vector_close(apply(y90, [1.0, 0.0, 0.0]), [0.0, 0.0, -1.0], "Y90 X");

    type AxisCheck = (BallActionRotationAxis, f64, [f64; 3], [f64; 3], [f64; 3]);
    let checks: [AxisCheck; 7] = [
        (
            BallActionRotationAxis::XAxis,
            180.0,
            [1.0, 0.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, -1.0],
        ),
        (
            BallActionRotationAxis::YAxis,
            180.0,
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, -1.0],
        ),
        (
            BallActionRotationAxis::ZAxis,
            180.0,
            [-1.0, 0.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
        ),
        (
            BallActionRotationAxis::XyDiagonal,
            180.0,
            [0.0, 1.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
        ),
        (
            BallActionRotationAxis::XzDiagonal,
            180.0,
            [0.0, 0.0, 1.0],
            [0.0, -1.0, 0.0],
            [1.0, 0.0, 0.0],
        ),
        (
            BallActionRotationAxis::YzDiagonal,
            180.0,
            [-1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0],
        ),
        (
            BallActionRotationAxis::XyzDiagonal,
            120.0,
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
        ),
    ];
    for (axis, degrees, x, y, z) in checks {
        let m = rotation_matrix(normalize3(axis_vector(axis)), degrees);
        assert_vector_close(
            apply(m, [1.0, 0.0, 0.0]),
            x,
            &format!("{axis:?} {degrees} X"),
        );
        assert_vector_close(
            apply(m, [0.0, 1.0, 0.0]),
            y,
            &format!("{axis:?} {degrees} Y"),
        );
        assert_vector_close(
            apply(m, [0.0, 0.0, 1.0]),
            z,
            &format!("{axis:?} {degrees} Z"),
        );
    }
    let xy_anti = rotation_matrix(
        normalize3(axis_vector(BallActionRotationAxis::XyAntiDiagonal)),
        180.0,
    );
    assert_vector_close(
        apply(xy_anti, [1.0, 0.0, 0.0]),
        [0.0, -1.0, 0.0],
        "XY anti X",
    );
    assert_vector_close(
        apply(xy_anti, [0.0, 1.0, 0.0]),
        [-1.0, 0.0, 0.0],
        "XY anti Y",
    );
    assert_vector_close(
        apply(xy_anti, [0.0, 0.0, 1.0]),
        [0.0, 0.0, -1.0],
        "XY anti Z",
    );
    let xz_anti = rotation_matrix(
        normalize3(axis_vector(BallActionRotationAxis::XzAntiDiagonal)),
        180.0,
    );
    assert_vector_close(
        apply(xz_anti, [1.0, 0.0, 0.0]),
        [0.0, 0.0, -1.0],
        "XZ anti X",
    );
    assert_vector_close(
        apply(xz_anti, [0.0, 1.0, 0.0]),
        [0.0, -1.0, 0.0],
        "XZ anti Y",
    );
    assert_vector_close(
        apply(xz_anti, [0.0, 0.0, 1.0]),
        [-1.0, 0.0, 0.0],
        "XZ anti Z",
    );
}

#[test]
fn orientation_composes_axis_rotation_then_twist_in_the_documented_order() {
    // Q = R_axis(rotation) * R_z(twist_angle * q); normals map through Q^T.
    let axis_rotation = rotation_matrix(axis_vector(BallActionRotationAxis::XAxis), 90.0);
    let twist = rotation_matrix([0.0, 0.0, 1.0], 90.0);
    let orientation = mat_mul(axis_rotation, twist);
    let world = [0.0_f64, 0.0, 1.0];
    let local = [
        orientation[0][0] * world[0] + orientation[1][0] * world[1] + orientation[2][0] * world[2],
        orientation[0][1] * world[0] + orientation[1][1] * world[1] + orientation[2][1] * world[2],
        orientation[0][2] * world[0] + orientation[1][2] * world[1] + orientation[2][2] * world[2],
    ];
    // Rx^T maps Z->Y, then Rz^T maps Y->X: the twist applies last in world
    // space, i.e. first in the inverse mapping.
    assert_vector_close(local, [1.0, 0.0, 0.0], "Q^T world +Z");
    let reversed = mat_mul(twist, axis_rotation);
    let reversed_local = [
        reversed[0][0] * world[0] + reversed[1][0] * world[1] + reversed[2][0] * world[2],
        reversed[0][1] * world[0] + reversed[1][1] * world[1] + reversed[2][1] * world[2],
        reversed[0][2] * world[0] + reversed[1][2] * world[1] + reversed[2][2] * world[2],
    ];
    assert!(
        reversed_local != local,
        "the product order matters and must be R_axis * R_twist"
    );
}

#[test]
fn source_over_blends_overlapping_balls_in_row_major_order() {
    // 4x2 frame, pitch 2: two cells with anchors (1,1),(3,1), radius 1.5.
    let mut input = Vec::new();
    for _row in 0..2 {
        input.push([1.0_f32, 0.0, 0.0, 1.0]);
        input.push([1.0, 0.0, 0.0, 1.0]);
        input.push([0.0, 1.0, 0.0, 1.0]);
        input.push([0.0, 1.0, 0.0, 1.0]);
    }
    // Coverage counts: left ball [16,16,6,0], right ball [0,6,16,16].
    assert_eq!(hit_count(1.0, 1.0, 1.5, 1, 0), 16);
    assert_eq!(hit_count(3.0, 1.0, 1.5, 1, 0), 6);
    assert_eq!(hit_count(1.0, 1.0, 1.5, 2, 0), 6);
    assert_eq!(hit_count(3.0, 1.0, 1.5, 2, 0), 16);
    let output = render(
        4,
        2,
        &input,
        Args {
            grid_spacing: 2.0,
            ball_size: 150.0,
            coloring: 1,
            shading: 0.0,
            ..Args::default()
        },
    );
    let index = 1;
    // Left ball first: full coverage leaves opaque red; the right ball's
    // 6/16 coverage then contributes 0.375 green over it.
    close(
        f64::from(output[index][0]),
        0.625,
        1e-6,
        "red after source-over",
    );
    close(
        f64::from(output[index][1]),
        0.375,
        1e-6,
        "green after source-over",
    );
    close(f64::from(output[index][2]), 0.0, 1e-6, "blue");
    close(f64::from(output[index][3]), 1.0, 1e-6, "alpha");
    // Neighbor pixels: pure red at left, pure green at right, and the
    // reverse-overlap pixel fully opaque green.
    for (idx, expected) in [
        (0, [1.0_f32, 0.0, 0.0]),
        (2, [0.0, 1.0, 0.0]),
        (3, [0.0, 1.0, 0.0]),
        (4, [1.0, 0.0, 0.0]),
        (7, [0.0, 1.0, 0.0]),
    ] {
        close(
            f64::from(output[idx][0]),
            f64::from(expected[0]),
            1e-6,
            "neighbor red",
        );
        close(
            f64::from(output[idx][1]),
            f64::from(expected[1]),
            1e-6,
            "neighbor green",
        );
        close(f64::from(output[idx][3]), 1.0, 1e-6, "neighbor alpha");
    }
    let row1 = 5;
    close(f64::from(output[row1][0]), 0.625, 1e-6, "row 1 red");
    close(f64::from(output[row1][1]), 0.375, 1e-6, "row 1 green");
}

#[test]
fn rendering_is_deterministic_stateless_and_matches_the_in_place_adapter() {
    let input = pattern(23, 17);
    let grade = Args {
        grid_spacing: 5.0,
        ball_size: 130.0,
        coloring: 3,
        shading: -40.0,
        scatter: 6.0,
        scatter_motion: 35.0,
        displace: 3.0,
        displace_property: 6,
        twist_angle: 70.0,
        twist_property: 11,
        rotation_axis: 7,
        rotation: 33.0,
    }
    .grade();
    let first = render_with(23, 17, &input, &grade);
    let other_input = pattern(9, 11);
    let other_grade = Args {
        ball_size: 20.0,
        grid_spacing: 2.0,
        ..Args::default()
    }
    .grade();
    let _ = render_with(9, 11, &other_input, &other_grade);
    let second = render_with(23, 17, &input, &grade);
    assert_eq!(
        first, second,
        "no cross-frame state may leak into the next call"
    );

    let mut pixels = input.clone();
    let mut checkpoints = 0_usize;
    let mut checkpoint = || {
        checkpoints += 1;
        Ok::<(), &'static str>(())
    };
    let changed = apply_ball_action_f32_controlled(&mut pixels, 23, 17, &grade, &mut checkpoint);
    assert!(
        changed.expect("adapter succeeds"),
        "nonempty frames report a change"
    );
    assert_eq!(pixels, first);
    assert!(
        checkpoints > 0,
        "the cooperative checkpoint must be observed"
    );
}

#[test]
fn cancellation_is_propagated_and_leaves_the_original_frame_untouched() {
    let mut pixels = uniform(1024, 1024, [0.5, 0.25, 0.75, 1.0]);
    let original = pixels.clone();
    let grade = Args {
        grid_spacing: 5.0,
        ball_size: 2000.0,
        shading: 50.0,
        ..Args::default()
    }
    .grade();
    let mut calls = 0_usize;
    let mut checkpoint = || {
        calls += 1;
        if calls >= 3 {
            Err("cancelled")
        } else {
            Ok(())
        }
    };
    let result = apply_ball_action_f32_controlled(&mut pixels, 1024, 1024, &grade, &mut checkpoint);
    assert!(matches!(
        result,
        Err(BallActionControlledError::Checkpoint("cancelled"))
    ));
    assert_eq!(calls, 3);
    assert_eq!(
        pixels, original,
        "cancellation must not publish a partial frame"
    );

    // Domain errors are distinguished from checkpoint errors and are also
    // staged before any pixel is changed.
    let mut short = vec![[1.0_f32, 1.0, 1.0, 1.0]; 3];
    let short_original = short.clone();
    let mut never_called =
        || -> Result<(), &'static str> { unreachable!("buffer error precedes work") };
    let result = apply_ball_action_f32_controlled(&mut short, 2, 2, &grade, &mut never_called);
    assert!(matches!(
        result,
        Err(BallActionControlledError::BallAction(
            BallActionError::InvalidPixelBuffer
        ))
    ));
    assert_eq!(short, short_original);

    // Empty extents bypass even the checkpoint.
    let mut empty: Vec<[f32; 4]> = Vec::new();
    let mut count = 0_usize;
    let mut checkpoint = || {
        count += 1;
        Ok::<(), &'static str>(())
    };
    let result = apply_ball_action_f32_controlled(&mut empty, 0, 5, &grade, &mut checkpoint);
    assert!(matches!(result, Ok(false)));
    assert_eq!(count, 0);
}

#[test]
fn an_error_never_leaves_nonfinite_or_negative_zero_pixels() {
    for args in [
        unlit(),
        Args { coloring: 1, ..unlit() },
        Args { coloring: 3, ..unlit() },
        Args {
            shading: 100.0,
            scatter: 3.0,
            scatter_motion: 12.0,
            displace: -2.0,
            ..Args::default()
        },
    ] {
        let input = pattern(13, 9);
        let output = render(13, 9, &input, args);
        for pixel in &output {
            assert!(pixel.iter().all(|v| v.is_finite()));
            assert!(pixel[3] >= 0.0 && pixel[3] <= 1.0);
            if pixel[3] == 0.0 {
                assert_eq!(pixel.map(f32::to_bits), [0; 4]);
            }
            for value in pixel {
                assert_ne!(
                    value.to_bits(),
                    0x8000_0000,
                    "negative zero must be canonicalized"
                );
            }
        }
    }
}

#[test]
fn displaced_nearest_rim_retains_exact_radial_boundaries_only_when_collinear() {
    let sample = |radial, from_anchor, from_disk| {
        radial_rim_texels(radial, from_anchor, from_disk, 6.25, [5., 5.])
    };
    assert_eq!(sample([4., 3.], [-4., -3.], [-2.4, -1.8]), Some([0.5, 1.0]));
    assert_eq!(sample([12., -9.], [0., 0.], [2.4, -1.8]), Some([4.5, 1.0]));
    assert_eq!(sample([0., 0.], [0., 0.], [3., 0.]), None);
    assert_eq!(sample([0., 1.], [0., 1.], [0., 1.]), None);
    assert_eq!(sample([4., 3.], [1., 2.], [2.4, 1.8]), None);
    // The products both round to 1.0, but their residuals differ.
    assert_eq!(
        sample(
            [1.0 + f64::EPSILON, 1.0],
            [1.0, 1.0 - f64::EPSILON * 0.5],
            [3., 3.]
        ),
        None
    );
}

#[test]
fn saturation_displacement_at_the_nominal_anchor_selects_the_upper_texel_on_a_tie() {
    let pixels: Vec<_> = (0u32..31 * 23)
        .map(|i| {
            let bits = i.wrapping_mul(0xdef0_1535);
            let channel = |shift: u32| (((bits >> shift) & 255) as f32 - 11.) / 170.;
            [
                channel(0),
                channel(8),
                channel(16),
                if i % 4 == 0 { 0. } else { 1. },
            ]
        })
        .collect();
    let grade = BallActionGrade::new(5., 100., 1, -87., 0., -83., 5., 7, 0., 6, 7, 0.).unwrap();
    let mut output = pixels.clone();
    ball_action_frame_f32(&pixels, &mut output, 31, 23, &grade).unwrap();
    // At (27.5,2.5) the radial direction is (12,-9)/15. Clamping
    // to the disk puts the vertical lookup exactly at (1-3/5)*5/2 = 1.
    assert_eq!(pixels[29][3], 1.);
    assert_eq!(pixels[31 + 29][3], 0.);
    assert_eq!(output[2 * 31 + 27], [0.; 4]);
}

#[test]
fn periodic_texture_lattice_is_bounded_by_geometry_and_preserves_tail_lengths() {
    for (pitch, period) in [(5.0, 1), (5.5, 2), (4.25, 4), (7.4, 5)] {
        let grade = BallActionGrade {
            grid_spacing: pitch,
            rotation: 90.,
            ..Default::default()
        };
        let (start, side, phases, orientations) = grade.gpu_texture_lattice();
        assert_eq!(orientations, 1);
        assert_eq!(phases, period);
        let table = grade.gpu_texture_coordinates([17, 19]).unwrap();
        assert_eq!(table.len(), (side * side) as usize);
        let extent = side / period;
        for i in 0..(17. / pitch).ceil() as usize {
            let (x0, x1) = cell_range(i, pitch, 17);
            if x1 == x0 {
                continue;
            }
            let tx = (i as u32 % period) * extent + (-start).max(0) as u32;
            let term = table[tx as usize][0];
            let k = if i + 1 == (17. / pitch).ceil() as usize {
                2
            } else {
                0
            };
            let world = hemisphere(
                x0 as f64 + 0.5 - (i as f64 + 0.5) * pitch,
                f64::from(start) + 0.5 - pitch * 0.5,
                pitch * 0.5,
            );
            let [u, _] = local_uv(world, grade.orientation());
            close(
                f64::from(term[k]) + f64::from(term[k + 1]),
                u * (x1 - x0) as f64,
                1e-11,
                "texture coordinate",
            );
        }
    }
    let twist = BallActionGrade { twist_angle: 180., ..Default::default() };
    assert_eq!(twist.gpu_texture_lattice(), (0, 5, 1, 8));
    assert_eq!(
        twist.gpu_texture_coordinates([37, 29]).unwrap().len(),
        8 * 25
    );
    for grade in [
        BallActionGrade { scatter: 1., ..Default::default() },
        BallActionGrade { displace: 2., ..Default::default() },
        BallActionGrade { grid_spacing: 7.123456, ..Default::default() },
        BallActionGrade {
            grid_spacing: 48.125,
            ball_size: 2000.,
            ..Default::default()
        },
    ] {
        assert!(grade.gpu_texture_coordinates([4096, 2160]).unwrap().is_empty());
    }
}

use crate::EffectNodeExt;
use crate::{EffectRenderOp, EffectType};
use mondrian_core::automation::{ParameterUnit, PropertyMutation, PropertyValue};
use mondrian_core::types::WorkingColorSpace;
use mondrian_core::PropertyHost;

const BALL_ACTION_TEST_WORKING_SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn timeline_zero() -> mondrian_core::TimelineTime {
    mondrian_core::TimelineTime::new(0, 25).expect("valid frame-zero time")
}

fn default_ball_action_graph() -> crate::graph::EffectRenderGraph {
    let node = EffectNodeExt::with_defaults(EffectType::BallAction);
    crate::build_effect_render_graph(&[node], timeline_zero(), BALL_ACTION_TEST_WORKING_SPACE)
        .expect("build default Ball Action graph")
}

fn ball_action_op(graph: &crate::graph::EffectRenderGraph) -> &EffectRenderOp {
    for node in &graph.nodes {
        match &node.kind {
            crate::graph::EffectGraphNodeKind::UnaryEffect { op, .. }
            | crate::graph::EffectGraphNodeKind::DomainEffect { op, .. } => {
                if matches!(op, EffectRenderOp::BallAction { .. }) {
                    return op;
                }
            }
            _ => {}
        }
    }
    panic!("graph has no BallAction operation");
}

fn authored_ball_action_grade() -> BallActionGrade {
    match ball_action_op(&default_ball_action_graph()) {
        EffectRenderOp::BallAction { grade } => *grade,
        _ => unreachable!("ball_action_op only returns a BallAction operation"),
    }
}

#[derive(Clone, Copy)]
enum AuthoredValue {
    Number(f64),
    Key(&'static str),
}

impl AuthoredValue {
    fn property_value(self) -> PropertyValue {
        match self {
            Self::Number(value) => PropertyValue::Double(value),
            Self::Key(key) => PropertyValue::Enum(key.to_owned()),
        }
    }
}

fn asserted_authored_grade_has(grade: &BallActionGrade, parameter: &str, authored: AuthoredValue) {
    match (parameter, authored) {
        ("grid_spacing", AuthoredValue::Number(value)) => assert_eq!(grade.grid_spacing(), value),
        ("ball_size", AuthoredValue::Number(value)) => assert_eq!(grade.ball_size(), value),
        ("coloring", AuthoredValue::Key(key)) => assert_eq!(grade.coloring().key(), key),
        ("shading", AuthoredValue::Number(value)) => assert_eq!(grade.shading(), value),
        ("scatter", AuthoredValue::Number(value)) => assert_eq!(grade.scatter(), value),
        ("scatter_motion", AuthoredValue::Number(value)) => {
            assert_eq!(grade.scatter_motion(), value);
        }
        ("displace", AuthoredValue::Number(value)) => assert_eq!(grade.displace(), value),
        ("displace_property", AuthoredValue::Key(key)) => {
            assert_eq!(grade.displace_property().key(), key);
        }
        ("twist_angle", AuthoredValue::Number(value)) => assert_eq!(grade.twist_angle(), value),
        ("twist_property", AuthoredValue::Key(key)) => {
            assert_eq!(grade.twist_property().key(), key)
        }
        ("rotation_axis", AuthoredValue::Key(key)) => assert_eq!(grade.rotation_axis().key(), key),
        ("rotation", AuthoredValue::Number(value)) => assert_eq!(grade.rotation(), value),
        (parameter, _) => panic!("unexpected authored case {parameter}"),
    }
}

fn build_ball_action_graph(
    parameter: &str,
    authored: AuthoredValue,
) -> crate::graph::EffectRenderGraph {
    let mut node: crate::EffectNode = EffectNodeExt::with_defaults(EffectType::BallAction);
    node.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::BallAction.property_path(parameter),
        value: authored.property_value(),
    })
    .unwrap_or_else(|error| panic!("author Ball Action {parameter}: {error}"));
    crate::build_effect_render_graph(&[node], timeline_zero(), BALL_ACTION_TEST_WORKING_SPACE)
        .unwrap_or_else(|error| panic!("build Ball Action {parameter}: {error}"))
}

#[test]
fn identity_registration_and_category_match_the_workbook() {
    let effect_type = EffectType::BallAction;
    assert_eq!(effect_type.key(), "builtin.ball_action");
    assert_eq!(effect_type.display_name(), "球阵");
    assert_eq!(effect_type.category_path(), vec!["粒子与模拟"]);
    assert_eq!(effect_type.property_namespace(), "ball_action");
    assert_eq!(
        EffectType::from_key("builtin.ball_action"),
        EffectType::BallAction
    );
    assert_eq!(
        EffectType::BallAction.property_path("grid_spacing"),
        "effect.ball_action.grid_spacing"
    );
    assert_eq!(
        EffectType::BallAction.property_path("rotation"),
        "effect.ball_action.rotation"
    );

    let definition =
        crate::effect_definition(&effect_type).expect("registered Ball Action definition");
    assert_eq!(definition.key(), "builtin.ball_action");
    assert_eq!(definition.display_name(), "球阵");
    assert_eq!(definition.category_path(), ["粒子与模拟"]);
    assert!(definition.has_evaluator());
    assert_eq!(definition.default_properties().iter().count(), 12);
    assert_eq!(
        definition.execution_contract().topology,
        crate::EffectGraphTopology::LinearChain
    );
    assert_eq!(
        definition.execution_contract().state_model,
        crate::EffectStateModel::Stateless
    );
}

#[test]
fn schema_declares_every_control_unit_bounds_default_and_bilingual_enum_table() {
    let effect_type = EffectType::BallAction;
    let definition = crate::effect_definition(&effect_type).expect("Ball Action definition");
    let properties = definition.default_properties();

    type NumericControl = (
        &'static str,
        PropertyValue,
        ParameterUnit,
        Option<(f64, f64)>,
    );
    let numeric_controls: [NumericControl; 12] = [
        (
            "grid_spacing",
            PropertyValue::Double(5.0),
            ParameterUnit::Pixels,
            Some((0.0, 50.0)),
        ),
        (
            "ball_size",
            PropertyValue::Double(100.0),
            ParameterUnit::Percent,
            Some((0.0, 2000.0)),
        ),
        (
            "coloring",
            PropertyValue::Enum("2".to_owned()),
            ParameterUnit::Unitless,
            None,
        ),
        (
            "shading",
            PropertyValue::Double(-75.0),
            ParameterUnit::Unitless,
            Some((-100.0, 100.0)),
        ),
        (
            "scatter",
            PropertyValue::Double(0.0),
            ParameterUnit::Pixels,
            Some((-1024.0, 1024.0)),
        ),
        (
            "scatter_motion",
            PropertyValue::Double(0.0),
            ParameterUnit::Degrees,
            None,
        ),
        (
            "displace",
            PropertyValue::Double(0.0),
            ParameterUnit::Pixels,
            Some((-1024.0, 1024.0)),
        ),
        (
            "displace_property",
            PropertyValue::Enum("4".to_owned()),
            ParameterUnit::Unitless,
            None,
        ),
        (
            "twist_angle",
            PropertyValue::Double(0.0),
            ParameterUnit::Degrees,
            None,
        ),
        (
            "twist_property",
            PropertyValue::Enum("1".to_owned()),
            ParameterUnit::Unitless,
            None,
        ),
        (
            "rotation_axis",
            PropertyValue::Enum("1".to_owned()),
            ParameterUnit::Unitless,
            None,
        ),
        (
            "rotation",
            PropertyValue::Double(0.0),
            ParameterUnit::Degrees,
            None,
        ),
    ];
    let mut message_ids = HashSet::new();
    for (parameter, default, unit, range) in numeric_controls {
        let property = properties
            .property(&effect_type.property_path(parameter))
            .unwrap_or_else(|| panic!("schema control {parameter}"));
        let schema = &property.descriptor.schema;
        assert_eq!(schema.default_value, default, "{parameter} default");
        assert_eq!(
            property.evaluate(timeline_zero()),
            default,
            "{parameter} evaluated default"
        );
        assert_eq!(schema.unit, unit, "{parameter} unit");
        assert_eq!(
            schema.message_id,
            format!("mondrian.effect.builtin.ball_action.{parameter}.label"),
            "{parameter} label message id"
        );
        assert!(message_ids.insert(schema.message_id.clone()));
        match (range, schema.numeric.as_ref()) {
            (Some((min, max)), Some(numeric)) => {
                let contract = numeric.first().expect("one numeric contract per f64 field");
                assert_eq!(contract.hard_range.min, min, "{parameter} minimum");
                assert_eq!(contract.hard_range.max, max, "{parameter} maximum");
                assert_eq!(contract.step, Some(1.0), "{parameter} step");
                assert_eq!(schema.enum_options.len(), 0, "{parameter} has no options");
            }
            (None, None) => assert!(
                schema.numeric.is_none(),
                "{parameter} has no numeric contract"
            ),
            _ => panic!("{parameter} numeric contract does not match its declared range"),
        }
    }

    struct EnumControl {
        parameter: &'static str,
        default_key: &'static str,
        options: &'static [BallActionOption],
    }
    let enum_controls = [
        EnumControl {
            parameter: "coloring",
            default_key: "2",
            options: &BALL_ACTION_COLORING_OPTIONS[..],
        },
        EnumControl {
            parameter: "displace_property",
            default_key: "4",
            options: &BALL_ACTION_DISPLACE_PROPERTY_OPTIONS[..],
        },
        EnumControl {
            parameter: "twist_property",
            default_key: "1",
            options: &BALL_ACTION_TWIST_PROPERTY_OPTIONS[..],
        },
        EnumControl {
            parameter: "rotation_axis",
            default_key: "1",
            options: &BALL_ACTION_ROTATION_AXIS_OPTIONS[..],
        },
    ];
    for control in enum_controls {
        let property = properties
            .property(&effect_type.property_path(control.parameter))
            .unwrap_or_else(|| panic!("schema control {}", control.parameter));
        let schema = &property.descriptor.schema;
        assert_eq!(
            schema.default_value,
            PropertyValue::Enum(control.default_key.to_owned())
        );
        assert_eq!(schema.unit, ParameterUnit::Unitless);
        assert_eq!(
            schema.message_id,
            format!(
                "mondrian.effect.builtin.ball_action.{}.label",
                control.parameter
            )
        );
        assert!(schema.numeric.is_none());
        assert_eq!(
            schema.enum_options.len(),
            control.options.len(),
            "{} option count",
            control.parameter
        );
        for (schema_option, expected) in schema.enum_options.iter().zip(control.options.iter()) {
            assert_eq!(
                schema_option.key,
                expected.code.to_string(),
                "{} option key",
                control.parameter
            );
            assert_eq!(
                schema_option.display_name, expected.zh,
                "{} zh caption",
                control.parameter
            );
            assert_eq!(
                schema_option.message_id,
                format!(
                    "mondrian.effect.ball_action.{}.{}",
                    control.parameter, expected.code
                ),
                "{} option message id",
                control.parameter
            );
            assert!(message_ids.insert(schema_option.message_id.clone()));
        }
    }

    assert!(properties.property("builtin.ball_action.no_such_parameter").is_none());
    // 12 parameter labels plus 34 enumeration captions are the schema's 46 localized addresses.
    assert_eq!(message_ids.len(), 46);
    assert_eq!(message_ids.len() + 2, 48);
}

#[test]
fn graph_builder_compiles_defaults_to_one_typed_ball_action_operation() {
    let graph = default_ball_action_graph();
    let grade = authored_ball_action_grade();
    assert_eq!(grade, Args::default().grade());
    let mut ball_action_ops = 0;
    for node in &graph.nodes {
        if let crate::graph::EffectGraphNodeKind::UnaryEffect { op, .. }
        | crate::graph::EffectGraphNodeKind::DomainEffect { op, .. } = &node.kind
            && matches!(op, EffectRenderOp::BallAction { .. })
        {
            ball_action_ops += 1;
        }
    }
    assert_eq!(ball_action_ops, 1);
    let compiled = crate::compile_reference_render_graph(graph).expect("compile Ball Action graph");
    assert_ne!(compiled.signature_hash(), 0);
}

#[test]
fn graph_builder_wires_all_twelve_controls_and_changes_compiled_signatures() {
    let baseline = crate::compile_reference_render_graph(default_ball_action_graph())
        .expect("compile default Ball Action graph");
    let mut signatures = HashSet::from([baseline.signature_hash()]);
    let mut op_hashes = {
        let graph = default_ball_action_graph();
        let mut hasher = DefaultHasher::new();
        ball_action_op(&graph).hash_signature(&mut hasher);
        HashSet::from([hasher.finish()])
    };

    let cases: [(&str, AuthoredValue); 12] = [
        ("grid_spacing", AuthoredValue::Number(7.5)),
        ("ball_size", AuthoredValue::Number(140.0)),
        ("coloring", AuthoredValue::Key("3")),
        ("shading", AuthoredValue::Number(25.0)),
        ("scatter", AuthoredValue::Number(12.0)),
        ("scatter_motion", AuthoredValue::Number(45.0)),
        ("displace", AuthoredValue::Number(8.0)),
        ("displace_property", AuthoredValue::Key("7")),
        ("twist_angle", AuthoredValue::Number(60.0)),
        ("twist_property", AuthoredValue::Key("5")),
        ("rotation_axis", AuthoredValue::Key("4")),
        ("rotation", AuthoredValue::Number(30.0)),
    ];
    for (parameter, authored) in cases {
        let graph = build_ball_action_graph(parameter, authored);
        let grade = match ball_action_op(&graph) {
            EffectRenderOp::BallAction { grade } => *grade,
            _ => unreachable!(),
        };
        asserted_authored_grade_has(&grade, parameter, authored);
        let mut hasher = DefaultHasher::new();
        ball_action_op(&graph).hash_signature(&mut hasher);
        assert!(
            op_hashes.insert(hasher.finish()),
            "{parameter} must reach the operation hash"
        );
        let compiled =
            crate::compile_reference_render_graph(graph).expect("compile authored graph");
        assert!(
            signatures.insert(compiled.signature_hash()),
            "{parameter} must change the compiled graph signature"
        );
    }
    assert_eq!(signatures.len(), 13);
    assert_eq!(op_hashes.len(), 13);
}

#[test]
fn graph_builder_accepts_inclusive_bounds_canonical_negative_zero_and_rejects_invalid_authors() {
    for (parameter, value) in [
        ("grid_spacing", 0.0_f64),
        ("grid_spacing", 50.0),
        ("ball_size", 0.0),
        ("ball_size", 2000.0),
        ("shading", -100.0),
        ("shading", 100.0),
        ("scatter", -1024.0),
        ("scatter", 1024.0),
        ("scatter_motion", -1.0e300),
        ("scatter_motion", 1.0e300),
        ("displace", -1024.0),
        ("displace", 1024.0),
        ("twist_angle", -1.0e300),
        ("twist_angle", 1.0e300),
        ("rotation", -1.0e300),
        ("rotation", 1.0e300),
    ] {
        let _ = build_ball_action_graph(parameter, AuthoredValue::Number(value));
    }

    for parameter in [
        "grid_spacing",
        "ball_size",
        "shading",
        "scatter",
        "scatter_motion",
        "displace",
        "twist_angle",
        "rotation",
    ] {
        let graph = build_ball_action_graph(parameter, AuthoredValue::Number(-0.0));
        let grade = match ball_action_op(&graph) {
            EffectRenderOp::BallAction { grade } => *grade,
            _ => unreachable!(),
        };
        let stored = match parameter {
            "grid_spacing" => grade.grid_spacing(),
            "ball_size" => grade.ball_size(),
            "shading" => grade.shading(),
            "scatter" => grade.scatter(),
            "scatter_motion" => grade.scatter_motion(),
            "displace" => grade.displace(),
            "twist_angle" => grade.twist_angle(),
            "rotation" => grade.rotation(),
            _ => unreachable!(),
        };
        assert_eq!(
            stored.to_bits(),
            0,
            "{parameter} signed zero must canonicalize"
        );
    }

    let invalid_authors: [(&str, PropertyValue); 20] = [
        ("grid_spacing", PropertyValue::Double(-0.1)),
        ("grid_spacing", PropertyValue::Double(50.1)),
        ("grid_spacing", PropertyValue::Double(f64::NAN)),
        ("ball_size", PropertyValue::Double(2000.1)),
        ("ball_size", PropertyValue::Double(f64::NEG_INFINITY)),
        ("shading", PropertyValue::Double(-100.1)),
        ("shading", PropertyValue::Double(100.1)),
        ("scatter", PropertyValue::Double(-1024.5)),
        ("scatter", PropertyValue::Double(1024.5)),
        ("scatter", PropertyValue::Double(f64::NAN)),
        ("scatter_motion", PropertyValue::Double(f64::INFINITY)),
        ("displace", PropertyValue::Double(f64::NEG_INFINITY)),
        ("twist_angle", PropertyValue::Double(f64::NAN)),
        ("rotation", PropertyValue::Double(f64::INFINITY)),
        ("coloring", PropertyValue::Double(2.0)),
        ("coloring", PropertyValue::Enum("0".to_owned())),
        ("coloring", PropertyValue::Enum("4".to_owned())),
        ("displace_property", PropertyValue::Enum("10".to_owned())),
        ("twist_property", PropertyValue::Enum("14".to_owned())),
        (
            "rotation_axis",
            PropertyValue::Enum("not-a-code".to_owned()),
        ),
    ];
    for (parameter, value) in invalid_authors {
        let mut node: crate::EffectNode = EffectNodeExt::with_defaults(EffectType::BallAction);
        let authored = node.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::BallAction.property_path(parameter),
            value,
        });
        if authored.is_ok() {
            assert!(
                crate::build_effect_render_graph(
                    &[node],
                    timeline_zero(),
                    BALL_ACTION_TEST_WORKING_SPACE
                )
                .is_err(),
                "{parameter} with invalid authored state must not build"
            );
        }
    }
}

#[test]
fn requirements_charge_the_accumulator_and_only_source_driven_means() {
    let graph = default_ball_action_graph();
    let op = ball_action_op(&graph);
    let requirements = crate::graph::render_op_requirements(op);
    assert_eq!(
        requirements.execution_modes,
        crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        requirements.roi_from_effect_input,
        crate::EffectRoiPropagation::FullFrame
    );
    assert_eq!(
        requirements.determinism,
        crate::EffectDeterminism::Deterministic
    );
    assert_eq!(
        requirements.temporal_input,
        crate::EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(
        requirements.resource_lifetime,
        crate::EffectResourceLifetime::Frame
    );
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(op), 1);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(op),
        2
    );
    let displaced = EffectRenderOp::BallAction {
        grade: BallActionGrade { displace: 8.0, ..Default::default() },
    };
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&displaced),
        2
    );
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(op, 64, 64),
        0
    );
}

#[test]
fn cpu_f32_adapter_renders_full_frames_and_rejects_partial_roi_without_touching_pixels() {
    use std::convert::Infallible;
    let graph = default_ball_action_graph();
    let op = ball_action_op(&graph).clone();
    let (width, height) = (9_usize, 7_usize);
    let input = pattern(width, height);
    let expected = render_with(width, height, &input, &Args::default().grade());

    let mut checkpoint = || Ok::<(), Infallible>(());
    let mut working = input.clone();
    let outcome = crate::adjustment::apply_render_op_f32_region_controlled(
        &mut working,
        crate::adjustment::EffectRasterRegion::full_frame(width as u32, height as u32),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut checkpoint,
    );
    assert!(
        outcome.is_ok(),
        "full-frame Ball Action must be admitted and run"
    );
    assert_eq!(working, expected);
    assert_eq!(working, render(width, height, &input, Args::default()));

    let mut partial_working = input.clone();
    let before = partial_working.clone();
    let mut checkpoint = || Ok::<(), Infallible>(());
    let outcome = crate::adjustment::apply_render_op_f32_region_controlled(
        &mut partial_working,
        crate::adjustment::EffectRasterRegion::new(width as u32, height as u32, 1, 1, 4, 3),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut checkpoint,
    );
    assert!(
        matches!(outcome, Ok(false)),
        "partial ROI Ball Action must be declined"
    );
    assert_eq!(
        partial_working, before,
        "declined ROI must not modify its buffer"
    );
}

#[test]
fn gpu_route_requires_a_single_full_grid_spatial_stage_and_retains_the_shape_tag() {
    let graph = default_ball_action_graph();
    let op = ball_action_op(&graph).clone();
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(&op),
        181
    );
    let compiled = crate::compile_reference_render_graph(graph).expect("compile Ball Action graph");
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    let [crate::EffectGpuStage::Spatial { node_id, pass }] = pipeline.stages() else {
        panic!("expected one spatial stage")
    };
    assert_eq!(pass.name(), "ball_action");
    assert_eq!(
        *pass,
        crate::EffectGpuSpatialPass::BallAction { grade: BallActionGrade::default() }
    );
    assert_eq!(
        (pass.horizontal_halo(), pass.vertical_halo()),
        (u32::MAX, u32::MAX)
    );
    for err in [
        crate::lower_effect_graph_to_gpu_plan(&compiled).expect_err("no fused plan"),
        crate::lower_effect_graph_node_to_gpu_point_plan(&compiled, *node_id)
            .expect_err("no fused point op"),
        crate::lower_effect_graph_nodes_to_gpu_plan(&compiled, &[*node_id])
            .expect_err("no fused tail"),
    ] {
        assert!(
            matches!(err, crate::gpu_plan::EffectGpuPlanBlocker::UnsupportedOperation {node_id: rejected, op:"ball_action"} if rejected == *node_id)
        );
    }
}

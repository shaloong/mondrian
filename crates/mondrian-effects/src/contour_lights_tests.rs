//! Unit and graph-level tests for GEN-16 `builtin.contour_lights`.
//!
//! These tests live as a child module of `contour_lights.rs` so they can exercise the
//! private contour, simplification and raster helpers directly while keeping
//! the public API limited to validated grades and the controlled entry points.

use super::*;
use mondrian_core::automation::PropertyMutation;
use mondrian_core::types::WorkingColorSpace;
use mondrian_core::{
    AssetId, Color, ColorFrameAlpha, ImageSampling, PropertyHost, PropertyValue, TimelineTime,
    VisualSourceReference,
};
use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;

fn grade() -> ContourLightsGrade {
    ContourLightsGrade::new(ContourLightsParameters::default())
        .expect("the schema defaults form a valid grade")
}

fn grade_with(change: impl FnOnce(&mut ContourLightsParameters)) -> ContourLightsGrade {
    let mut spec = ContourLightsParameters::default();
    change(&mut spec);
    ContourLightsGrade::new(spec).expect("the modified grade is valid")
}

fn grade_hash(grade: &ContourLightsGrade) -> u64 {
    let mut hasher = DefaultHasher::new();
    grade.hash_signature(&mut hasher);
    hasher.finish()
}

fn asset_reference() -> VisualSourceReference {
    VisualSourceReference::Asset {
        asset_id: AssetId::new(),
        retime: Default::default(),
    }
}

fn no_checkpoint() -> impl FnMut() -> Result<(), ()> {
    || Ok(())
}

fn zero_frame(width: usize, height: usize) -> Vec<[f32; 4]> {
    vec![[0.0, 0.0, 0.0, 1.0]; width * height]
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1.0e-9
}

fn changed_pixels(input: &[[f32; 4]], output: &[[f32; 4]]) -> usize {
    input.iter().zip(output).filter(|(before, after)| before != after).count()
}

// ---------------------------------------------------------------------------
// Schema / grade validation / hashing
// ---------------------------------------------------------------------------

#[test]
fn defaults_match_the_schema_and_identity_predicate() {
    let grade = grade();
    assert_eq!(grade.stroke(), ContourLightsStrokeSource::ImageContours);
    assert_eq!(grade.input_layer(), VisualSourceReference::Unbound);
    assert!(!grade.invert_input());
    assert_eq!(grade.if_layer_size_differs(), ContourLightsSizeFit::Stretch);
    assert_eq!(grade.channel(), ContourLightsChannel::Luminance);
    assert_eq!(grade.threshold(), 127.0);
    assert_eq!(grade.preblur(), 0.0);
    assert_eq!(grade.tolerance(), 0.5);
    assert_eq!(grade.render(), ContourLightsRender::Selected);
    assert_eq!(grade.selected_contour(), 1);
    assert_eq!(grade.if_shorter_contour(), ContourLightsShortRule::Reduce);
    assert_eq!(grade.path(), 0.0);
    assert_eq!(grade.segments(), 32);
    assert_eq!(grade.length(), 1.0);
    assert_eq!(
        grade.segment_distribution(),
        ContourLightsDistribution::Random
    );
    assert_eq!(grade.rotation(), 0.0);
    assert_eq!(grade.random_phase(), 0.0);
    assert_eq!(grade.random_seed(), 1);
    assert_eq!(grade.blend_mode(), ContourLightsBlend::Add);
    assert_eq!(grade.ink_rgb(), [1.0_f64, 1.0, 0.0]);
    assert_eq!(grade.width(), 2.0);
    assert_eq!(grade.hardness(), 0.0);
    assert_eq!(grade.start_opacity(), 1.0);
    assert_eq!(grade.mid_opacity(), 0.0);
    assert_eq!(grade.mid_position(), 0.5);
    assert_eq!(grade.end_opacity(), 0.0);
    assert!(
        !grade.is_identity(),
        "the default inks a fully opaque start"
    );
}

#[test]
fn schema_has_26_controls_in_workbook_order_with_units_and_options() {
    const NAMES: [&str; 26] = [
        "stroke",
        "input_layer",
        "invert_input",
        "if_layer_size_differs",
        "channel",
        "threshold",
        "preblur",
        "tolerance",
        "render",
        "selected_contour",
        "if_shorter_contour",
        "path",
        "segments",
        "length",
        "segment_distribution",
        "rotation",
        "random_phase",
        "random_seed",
        "blend_mode",
        "color",
        "width",
        "hardness",
        "start_opacity",
        "mid_opacity",
        "mid_position",
        "end_opacity",
    ];
    let effect = crate::instantiate_effect_node(crate::EffectType::ContourLights)
        .expect("ContourLights instantiates from the builtin library");
    let mut properties = effect.properties.iter().collect::<Vec<_>>();
    assert_eq!(properties.len(), 26, "exactly 26 authored controls");
    properties.sort_by_key(|(_, property)| {
        property.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX)
    });
    for (index, (name, (_, property))) in NAMES.iter().zip(&properties).enumerate() {
        let descriptor = &property.descriptor;
        let parameter_id = crate::EffectType::ContourLights
            .parameter_id(name)
            .expect("ContourLights declares every workbook parameter id");
        assert_eq!(
            descriptor.schema.parameter_id, parameter_id,
            "workbook position {index} is {name}"
        );
        assert_eq!(
            descriptor.ui_metadata.display_order,
            Some(index as u32),
            "declaration order matches the workbook order"
        );
        assert_eq!(
            descriptor.ui_metadata.group_name.as_deref(),
            Some("勾画"),
            "all controls share the single param group"
        );
        assert!(
            descriptor.schema.message_id.ends_with(".label"),
            "parameter message id is a localization label"
        );
    }
    let unit = |name: &str| {
        properties
            .iter()
            .find(|(_, property)| {
                property
                    .descriptor
                    .schema
                    .parameter_id
                    .as_str()
                    .ends_with(&format!(".contour_lights.{name}"))
            })
            .map(|(_, property)| property.descriptor.schema.unit)
    };
    let unit_of = |name: &str| {
        let index = NAMES.iter().position(|candidate| *candidate == name).unwrap();
        properties[index].1.descriptor.schema.unit
    };
    assert_eq!(
        unit_of("width"),
        mondrian_core::automation::ParameterUnit::Pixels
    );
    assert_eq!(
        unit_of("preblur"),
        mondrian_core::automation::ParameterUnit::Pixels
    );
    assert_eq!(
        unit_of("tolerance"),
        mondrian_core::automation::ParameterUnit::Pixels
    );
    assert_eq!(
        unit_of("rotation"),
        mondrian_core::automation::ParameterUnit::Degrees
    );
    assert_eq!(
        unit_of("length"),
        mondrian_core::automation::ParameterUnit::Normalized
    );
    assert_eq!(
        unit_of("threshold"),
        mondrian_core::automation::ParameterUnit::Unitless
    );
    assert!(unit("width").is_some());

    let option_counts = |name: &str| {
        let index = NAMES.iter().position(|candidate| *candidate == name).unwrap();
        let descriptor = &properties[index].1.descriptor;
        let options = &descriptor.schema.enum_options;
        assert!(!options.is_empty(), "{name} is a typed enum");
        assert_eq!(options.len(), descriptor.schema.enum_options.len());
        for option in options {
            assert!(!option.display_name.is_empty());
        }
        options
            .iter()
            .map(|option| {
                (
                    option.key.clone(),
                    option.display_name.clone(),
                    option.message_id.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let stroke = option_counts("stroke");
    assert_eq!(
        stroke.iter().map(|(key, _, _)| key.as_str()).collect::<Vec<_>>(),
        ["1", "2"]
    );
    assert_eq!(stroke[0].2, "mondrian.effect.contour_lights.stroke.1");
    assert_eq!(option_counts("if_layer_size_differs").len(), 2);
    let channels = option_counts("channel");
    assert_eq!(channels.len(), 9);
    assert_eq!(
        channels.iter().map(|(key, _, _)| key.as_str()).collect::<Vec<_>>(),
        ["1", "2", "3", "4", "5", "6", "7", "8", "9"]
    );
    assert_eq!(option_counts("render").len(), 2);
    assert_eq!(option_counts("if_shorter_contour").len(), 2);
    assert_eq!(option_counts("segment_distribution").len(), 2);
    let blends = option_counts("blend_mode");
    assert_eq!(blends.len(), 4);
    assert_eq!(
        blends.iter().map(|(_, name, _)| name.as_str()).collect::<Vec<_>>(),
        ["正常", "添加", "屏幕", "叠加"]
    );
    assert_eq!(
        crate::EffectType::ContourLights.display_name(),
        "勾画",
        "the localized schema display name matches the label"
    );
    assert_eq!(
        crate::EffectType::ContourLights.key(),
        "builtin.contour_lights"
    );

    // Typed enum keys reject unknown spellings.
    assert_eq!(
        ContourLightsChannel::from_key("9"),
        Some(ContourLightsChannel::Saturation)
    );
    assert_eq!(ContourLightsChannel::from_key("10"), None);
    assert_eq!(ContourLightsChannel::from_key(""), None);
    assert_eq!(
        ContourLightsStrokeSource::from_key("2"),
        Some(ContourLightsStrokeSource::MaskPaths)
    );
    assert_eq!(
        ContourLightsBlend::from_key("4"),
        Some(ContourLightsBlend::Overlay)
    );
    assert_eq!(ContourLightsBlend::from_key("Normal"), None);
    for options in [
        CONTOUR_LIGHTS_STROKE_OPTIONS.as_slice(),
        CONTOUR_LIGHTS_SIZE_OPTIONS.as_slice(),
        CONTOUR_LIGHTS_CHANNEL_OPTIONS.as_slice(),
        CONTOUR_LIGHTS_RENDER_OPTIONS.as_slice(),
        CONTOUR_LIGHTS_SHORTER_OPTIONS.as_slice(),
        CONTOUR_LIGHTS_DISTRIBUTION_OPTIONS.as_slice(),
        CONTOUR_LIGHTS_BLEND_OPTIONS.as_slice(),
    ] {
        for (index, option) in options.iter().enumerate() {
            assert_eq!(option.code, (index + 1) as u8);
            assert!(!option.zh.is_empty() && !option.en.is_empty());
        }
    }
}

#[test]
fn grade_rejects_non_finite_out_of_range_and_wrong_domain_values() {
    fn rejected(change: impl FnOnce(&mut ContourLightsParameters), expected: ContourLightsError) {
        let mut spec = ContourLightsParameters::default();
        change(&mut spec);
        assert_eq!(ContourLightsGrade::new(spec).unwrap_err(), expected);
    }
    rejected(
        |s| s.contours.threshold = f64::NAN,
        ContourLightsError::NonFinite("threshold"),
    );
    rejected(
        |s| s.contours.threshold = 255.5,
        ContourLightsError::OutOfRange("threshold"),
    );
    rejected(
        |s| s.contours.threshold = -0.5,
        ContourLightsError::OutOfRange("threshold"),
    );
    rejected(
        |s| s.contours.preblur = -0.1,
        ContourLightsError::OutOfRange("preblur"),
    );
    rejected(
        |s| s.contours.preblur = 50.5,
        ContourLightsError::OutOfRange("preblur"),
    );
    rejected(
        |s| s.contours.preblur = f64::INFINITY,
        ContourLightsError::NonFinite("preblur"),
    );
    rejected(
        |s| s.contours.tolerance = 5.1,
        ContourLightsError::OutOfRange("tolerance"),
    );
    rejected(
        |s| s.ink.width = 0.4,
        ContourLightsError::OutOfRange("width"),
    );
    rejected(
        |s| s.ink.width = 100.1,
        ContourLightsError::OutOfRange("width"),
    );
    rejected(
        |s| s.ink.width = f64::NAN,
        ContourLightsError::NonFinite("width"),
    );
    rejected(
        |s| s.ink.hardness = 1.1,
        ContourLightsError::OutOfRange("hardness"),
    );
    rejected(
        |s| s.ink.start_opacity = -0.1,
        ContourLightsError::OutOfRange("start_opacity"),
    );
    rejected(
        |s| s.ink.mid_opacity = 1.1,
        ContourLightsError::OutOfRange("mid_opacity"),
    );
    rejected(
        |s| s.ink.mid_opacity = -1.1,
        ContourLightsError::OutOfRange("mid_opacity"),
    );
    rejected(
        |s| s.ink.mid_position = 0.0001,
        ContourLightsError::OutOfRange("mid_position"),
    );
    rejected(
        |s| s.ink.mid_position = 0.9999,
        ContourLightsError::OutOfRange("mid_position"),
    );
    rejected(
        |s| s.ink.end_opacity = 1.1,
        ContourLightsError::OutOfRange("end_opacity"),
    );
    rejected(
        |s| s.dashes.length = -0.01,
        ContourLightsError::OutOfRange("length"),
    );
    rejected(
        |s| s.dashes.length = 1.01,
        ContourLightsError::OutOfRange("length"),
    );
    rejected(
        |s| s.dashes.path = f64::INFINITY,
        ContourLightsError::NonFinite("path"),
    );
    rejected(
        |s| s.dashes.rotation = f64::NEG_INFINITY,
        ContourLightsError::NonFinite("rotation"),
    );
    rejected(
        |s| s.dashes.random_phase = 1.1,
        ContourLightsError::OutOfRange("random_phase"),
    );
    rejected(
        |s| s.contours.selected_contour = 0,
        ContourLightsError::OutOfRange("selected_contour"),
    );
    rejected(
        |s| s.contours.selected_contour = 1_001,
        ContourLightsError::OutOfRange("selected_contour"),
    );
    rejected(
        |s| s.dashes.segments = 0,
        ContourLightsError::OutOfRange("segments"),
    );
    rejected(
        |s| s.dashes.segments = 251,
        ContourLightsError::OutOfRange("segments"),
    );
    rejected(
        |s| s.dashes.random_seed = 0,
        ContourLightsError::OutOfRange("random_seed"),
    );
    rejected(
        |s| s.dashes.random_seed = 1_001,
        ContourLightsError::OutOfRange("random_seed"),
    );
    rejected(
        |s| s.ink.ink_rgb = [f32::NAN, 0.0, 0.0],
        ContourLightsError::NonFinite("color"),
    );
    rejected(
        |s| s.ink.ink_rgb = [0.0, f32::INFINITY, 0.0],
        ContourLightsError::NonFinite("color"),
    );
    rejected(
        |s| s.ink.ink_rgb = [0.0, 0.0, f32::NEG_INFINITY],
        ContourLightsError::NonFinite("color"),
    );

    // The closed ranges accept their endpoints exactly; nothing is clamped.
    let mut low = ContourLightsParameters::default();
    low.contours.threshold = 0.0;
    low.contours.preblur = 0.0;
    low.contours.tolerance = 0.0;
    low.dashes.length = 0.0;
    low.ink.width = 0.5;
    low.ink.hardness = 0.0;
    low.ink.start_opacity = 0.0;
    low.ink.mid_opacity = -1.0;
    low.ink.mid_position = CONTOUR_LIGHTS_MIN_MID_POSITION;
    low.ink.end_opacity = 0.0;
    low.dashes.random_phase = 0.0;
    low.contours.selected_contour = 1_000;
    low.dashes.segments = 1;
    low.dashes.random_seed = 1_000;
    let grade = ContourLightsGrade::new(low).expect("closed lower/upper endpoints are valid");
    assert_eq!(grade.threshold(), 0.0);
    assert_eq!(grade.width(), 0.5);
    assert!(grade.is_identity(), "length 0 is an identity grade");

    // HDR ink components are finite and unbounded, including negative values.
    let hdr = grade_with(|s| {
        s.ink.ink_rgb = [-2.5, 3.0, 7.75];
        s.ink.blend_mode = ContourLightsBlend::Normal;
    });
    assert_eq!(hdr.ink_rgb(), [-2.5_f64, 3.0, 7.75]);
    assert_eq!(hdr.blend_mode(), ContourLightsBlend::Normal);
}

#[test]
fn negative_zero_is_canonicalized_and_hashes_like_positive_zero() {
    let positive = grade_with(|s| {
        s.dashes.path = 0.0;
        s.dashes.rotation = 0.0;
        s.dashes.random_phase = 0.0;
        s.contours.threshold = 0.0;
    });
    let negative = grade_with(|s| {
        s.dashes.path = -0.0;
        s.dashes.rotation = -0.0;
        s.dashes.random_phase = -0.0;
        s.contours.threshold = -0.0;
    });
    assert_eq!(positive, negative, "−0 and +0 are one authored value");
    assert_eq!(grade_hash(&positive), grade_hash(&negative));
    assert_eq!(negative.path().to_bits(), 0);
    assert_eq!(negative.rotation().to_bits(), 0);
    assert_eq!(negative.random_phase().to_bits(), 0);
    assert_eq!(negative.threshold().to_bits(), 0);
}

#[test]
fn hash_signature_covers_all_26_fields_including_mode_inactive_controls() {
    fn changes(change: impl FnOnce(&mut ContourLightsParameters)) {
        let mut spec = ContourLightsParameters::default();
        let base = ContourLightsGrade::new(spec).unwrap();
        change(&mut spec);
        let changed = ContourLightsGrade::new(spec).unwrap();
        assert_ne!(
            base, changed,
            "grade equality must observe a changed control"
        );
        assert_ne!(
            grade_hash(&base),
            grade_hash(&changed),
            "hash must observe a changed control"
        );
    }
    changes(|s| s.contours.stroke = ContourLightsStrokeSource::MaskPaths);
    changes(|s| s.contours.input_layer = asset_reference());
    changes(|s| s.contours.invert_input = true);
    changes(|s| s.contours.if_layer_size_differs = ContourLightsSizeFit::CenterCrop);
    changes(|s| s.contours.channel = ContourLightsChannel::Saturation);
    changes(|s| s.contours.threshold = 128.0);
    changes(|s| s.contours.preblur = 0.5);
    changes(|s| s.contours.tolerance = 0.4);
    changes(|s| s.contours.render = ContourLightsRender::All);
    changes(|s| s.contours.selected_contour = 2);
    changes(|s| s.contours.if_shorter_contour = ContourLightsShortRule::Skip);
    changes(|s| s.dashes.path = 0.25);
    changes(|s| s.dashes.segments = 31);
    changes(|s| s.dashes.length = 0.75);
    changes(|s| s.dashes.segment_distribution = ContourLightsDistribution::Even);
    changes(|s| s.dashes.rotation = 45.0);
    changes(|s| s.dashes.random_phase = 0.5);
    changes(|s| s.dashes.random_seed = 2);
    changes(|s| s.ink.blend_mode = ContourLightsBlend::Normal);
    changes(|s| s.ink.ink_rgb = [0.25, 0.5, 0.75]);
    changes(|s| s.ink.width = 3.0);
    changes(|s| s.ink.hardness = 0.5);
    changes(|s| s.ink.start_opacity = 0.9);
    changes(|s| s.ink.mid_opacity = 0.3);
    changes(|s| s.ink.mid_position = 0.6);
    changes(|s| s.ink.end_opacity = 0.4);

    // Inactive controls in mask mode still change the content hash: the
    // binding participates even though it is not used for analysis.
    let mask_mode = grade_with(|s| s.contours.stroke = ContourLightsStrokeSource::MaskPaths);
    let mask_mode_bound = grade_with(|s| {
        s.contours.stroke = ContourLightsStrokeSource::MaskPaths;
        s.contours.input_layer = asset_reference();
    });
    assert_ne!(grade_hash(&mask_mode), grade_hash(&mask_mode_bound));
    assert_ne!(mask_mode, mask_mode_bound);
}

#[test]
fn opacity_profile_is_piecewise_linear_around_the_mapped_midpoint() {
    let grade = grade_with(|s| {
        s.ink.start_opacity = 0.2;
        s.ink.mid_opacity = 0.4;
        s.ink.mid_position = 0.25;
        s.ink.end_opacity = 0.8;
    });
    assert!(approx(grade.mapped_mid_opacity(), 0.7));
    assert!(approx(grade.profile_opacity(0.0), 0.2));
    assert!(approx(grade.profile_opacity(0.125), 0.45));
    assert!(approx(grade.profile_opacity(0.25), 0.7));
    assert!(approx(
        grade.profile_opacity(0.5),
        0.7 + 0.1 * (0.25 / 0.75)
    ));
    assert!(approx(grade.profile_opacity(1.0), 0.8));

    let low = grade_with(|s| s.ink.mid_opacity = -1.0);
    assert_eq!(low.mapped_mid_opacity(), 0.0);
    assert_eq!(low.profile_opacity(low.mid_position()), 0.0);
    let high = grade_with(|s| s.ink.mid_opacity = 1.0);
    assert_eq!(high.mapped_mid_opacity(), 1.0);
    assert_eq!(high.profile_opacity(high.mid_position()), 1.0);

    let faded_out = grade_with(|s| {
        s.ink.start_opacity = 0.0;
        s.ink.mid_opacity = -1.0;
        s.ink.end_opacity = 0.0;
    });
    assert!(faded_out.is_identity(), "a zero profile inks nothing");
    let mid_visible = grade_with(|s| {
        s.ink.start_opacity = 0.0;
        s.ink.mid_opacity = 0.0;
        s.ink.end_opacity = 0.0;
    });
    assert!(!mid_visible.is_identity(), "mapped midpoint 0.5 is visible");
    assert_eq!(mid_visible.profile_opacity(0.5), 0.5);
    assert!(grade_with(|s| s.dashes.length = 0.0).is_identity());
}

// ---------------------------------------------------------------------------
// Scalar field: channels, Gaussian pre-blur, inversion, threshold
// ---------------------------------------------------------------------------

fn high_field(
    input: &[[f32; 4]],
    width: usize,
    height: usize,
    grade: &ContourLightsGrade,
) -> Vec<bool> {
    let mut checkpoint = no_checkpoint();
    build_high_field(input, width, height, grade, &mut checkpoint).expect("high field")
}

#[test]
fn scalar_channels_use_the_documented_project_formulas() {
    let sample = [1.0_f32, 0.2, 0.4, 0.5];
    let (red, green, blue, alpha) = (
        f64::from(sample[0]),
        f64::from(sample[1]),
        f64::from(sample[2]),
        f64::from(sample[3]),
    );
    assert!(approx(
        scalar_channel(sample, ContourLightsChannel::Luminance),
        0.2126 * red + 0.7152 * green + 0.0722 * blue
    ));
    assert!(approx(
        scalar_channel(sample, ContourLightsChannel::Red),
        1.0
    ));
    assert!(approx(
        scalar_channel(sample, ContourLightsChannel::Green),
        green
    ));
    assert!(approx(
        scalar_channel(sample, ContourLightsChannel::Blue),
        blue
    ));
    assert!(approx(
        scalar_channel(sample, ContourLightsChannel::Alpha),
        alpha
    ));
    assert!(approx(
        scalar_channel(sample, ContourLightsChannel::MaxRgb),
        1.0
    ));
    assert!(approx(
        scalar_channel(sample, ContourLightsChannel::MinRgb),
        green
    ));
    assert!(approx(
        scalar_channel(sample, ContourLightsChannel::MeanRgb),
        (red + green + blue) / 3.0
    ));
    assert!(approx(
        scalar_channel(sample, ContourLightsChannel::Saturation),
        (red - green) / red
    ));
    // A black pixel has zero saturation rather than a division by zero.
    assert_eq!(
        scalar_channel([0.0, 0.0, 0.0, 1.0], ContourLightsChannel::Saturation),
        0.0
    );
    // Alpha (the fourth channel) never affects the RGB-based channels.
    let opaque = scalar_channel(sample, ContourLightsChannel::Luminance);
    let mut transparent = sample;
    transparent[3] = 0.0;
    assert_eq!(
        scalar_channel(transparent, ContourLightsChannel::Luminance),
        opaque
    );
}

#[test]
fn threshold_is_f64_greater_or_equal_and_inversion_precedes_it() {
    let frame = vec![
        [0.4_f32, 0.4, 0.4, 1.0],
        [0.5_f32, 0.5, 0.5, 1.0],
        [0.6_f32, 0.6, 0.6, 1.0],
    ];
    let base = grade_with(|s| s.contours.channel = ContourLightsChannel::Red);
    assert_eq!(high_field(&frame, 3, 1, &base), vec![false, true, true]);
    let at_threshold = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.threshold = 127.5;
    });
    // 0.5 == 127.5/255 is on the high side: equality belongs to high.
    assert_eq!(
        high_field(&frame, 3, 1, &at_threshold),
        vec![false, true, true]
    );
    let lower = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.threshold = 0.0;
    });
    assert_eq!(high_field(&frame, 3, 1, &lower), vec![true, true, true]);
    let upper = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.threshold = 255.0;
    });
    assert_eq!(high_field(&frame, 3, 1, &upper), vec![false, false, false]);
    let inverted = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.invert_input = true;
    });
    // f <- 1-f then >= threshold: 0.6 vs 0.5 pairs with 0.4, 0.4 with 0.6.
    assert_eq!(high_field(&frame, 3, 1, &inverted), vec![true, true, false]);
    let inverted_upper = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.invert_input = true;
        s.contours.threshold = 255.0;
    });
    assert_eq!(high_field(&frame, 3, 1, &inverted_upper), vec![false; 3]);
}

#[test]
fn gaussian_preblur_uses_edge_clamped_separable_weights() {
    // A single bright column spreads symmetrically with clamped borders.
    let width = 5;
    let height = 1;
    let frame = (0..width)
        .map(|x| {
            if x == 2 {
                [1.0_f32; 4]
            } else {
                [0.0_f32, 0.0, 0.0, 1.0]
            }
        })
        .collect::<Vec<_>>();
    let grade = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.preblur = 1.0;
        s.contours.threshold = 32.0;
        s.contours.invert_input = false;
    });
    let high = high_field(&frame, width, height, &grade);
    assert!(high[2], "the blurred peak is 1.0");
    assert!(
        high[1] && high[3],
        "neighbor symmetry stays above the threshold"
    );
    assert!(!high[0] && !high[4], "far weights fall below threshold");

    // Edge clamp keeps the total weight of a constant field constant.
    let constant = vec![[1.0_f32, 0.0, 0.0, 1.0]; 5];
    let grade = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.preblur = 2.0;
        s.contours.threshold = 255.0;
        s.contours.invert_input = true;
    });
    let high = high_field(&constant, 5, 1, &grade);
    assert_eq!(high, vec![false; 5], "1 - 1 = 0 never reaches 1.0");

    // Pre-blur runs in scalar space on the selected channel.
    let grade = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Blue;
        s.contours.preblur = 1.0;
        s.contours.threshold = 0.0;
    });
    let frame = vec![[0.0_f32, 0.0, 0.0, 0.0], [0.0_f32, 0.0, 1.0, 0.0]];
    assert_eq!(
        high_field(&frame, 2, 1, &grade),
        vec![true, true],
        "a zero threshold marks every pixel high after blur"
    );
}

// ---------------------------------------------------------------------------
// Boundary topology, canonical order, RDP simplification
// ---------------------------------------------------------------------------

fn trace(high: &[bool], width: usize, height: usize, tolerance: f64) -> Vec<Contour> {
    let mut checkpoint = no_checkpoint();
    trace_image_contours(high, width, height, tolerance, &mut checkpoint).expect("trace")
}

#[test]
fn single_pixel_square_traces_to_four_canonical_corners() {
    let width = 3;
    let height = 3;
    let mut high = vec![false; 9];
    high[4] = true; // centre of a 3x3 frame
    let contours = trace(&high, width, height, 0.0);
    assert_eq!(contours.len(), 1);
    let contour = &contours[0];
    assert!(contour.closed);
    assert_eq!(contour.ordinal, 0);
    assert_eq!(contour.length, 4.0);
    let mut corners = contour
        .points
        .iter()
        .map(|p| (p.x.round() as i32, p.y.round() as i32))
        .collect::<Vec<_>>();
    assert_eq!(corners.len(), 4);
    corners.sort_unstable();
    assert_eq!(corners, vec![(1, 1), (1, 2), (2, 1), (2, 2)]);
    // Canonical anchor first: lexicographically smallest corner (x then y).
    assert_eq!(contour.points[0], DVec2::new(1.0, 1.0));
    // The canonical arclength parameter starts at the anchor.
    assert_eq!(contour.point_at(0.0), DVec2::new(1.0, 1.0));
    assert_eq!(contour.point_at(1.0), DVec2::new(2.0, 1.0));
}

#[test]
fn diagonal_pixels_stay_separate_and_four_connected_pixels_merge() {
    // Two squares touching only at a vertex: right-turn disambiguation keeps
    // them as two separate 4-connected boundary cycles.
    let mut diagonal = vec![false; 4];
    diagonal[0] = true;
    diagonal[3] = true;
    let contours = trace(&diagonal, 2, 2, 0.0);
    assert_eq!(
        contours.len(),
        2,
        "4-connected components do not merge diagonally"
    );
    assert_eq!(
        contours.iter().map(|c| c.length).collect::<Vec<_>>(),
        vec![4.0, 4.0]
    );
    assert_eq!(contours[0].ordinal, 0);
    assert_eq!(contours[1].ordinal, 1);
    assert!(contours[0].points[0].x <= contours[1].points[0].x);

    // Three squares sharing edges form one six-corner L outline, perimeter 8.
    let mut l_shape = vec![false; 9];
    l_shape[0] = true;
    l_shape[1] = true;
    l_shape[3] = true;
    let contours = trace(&l_shape, 3, 3, 0.0);
    assert_eq!(contours.len(), 1);
    assert_eq!(contours[0].length, 8.0);
    assert_eq!(contours[0].points.len(), 6);
    assert_eq!(contours[0].points[0], DVec2::new(0.0, 0.0));
}

#[test]
fn frame_border_and_interior_hole_produce_closed_loops_perimeter_correct() {
    let width = 5;
    let height = 5;
    let mut high = vec![true; width * height];
    high[2 * width + 2] = false; // a single-pixel hole in the centre
    let contours = trace(&high, width, height, 0.0);
    assert_eq!(
        contours.len(),
        2,
        "outer border and inner hole are separate loops"
    );
    assert_eq!(contours[0].length, 20.0, "outer 5x5 square perimeter");
    assert_eq!(contours[1].length, 4.0, "one-pixel hole perimeter");
    assert_eq!(contours[0].points[0], DVec2::new(0.0, 0.0));
    assert_eq!(contours[1].points[0], DVec2::new(2.0, 2.0));

    // A fully high frame has only the outer contour; outside the frame is low.
    let all_high = trace(&[true; 4], 2, 2, 0.0);
    assert_eq!(all_high.len(), 1);
    assert_eq!(all_high[0].length, 8.0);
    assert_eq!(
        trace(&[false; 4], 2, 2, 0.0).len(),
        0,
        "an all-low frame has no contours"
    );
}

#[test]
fn canonical_order_is_lexicographic_by_points_not_by_traversal_seed() {
    // Two identical single-pixel squares at (3,1) and (1,3): the square with
    // the smallest lexicographic point sorts first regardless of scan order.
    let width = 6;
    let height = 6;
    let mut high = vec![false; 36];
    high[width + 3] = true;
    high[3 * width + 1] = true;
    let contours = trace(&high, width, height, 0.0);
    assert_eq!(contours.len(), 2);
    assert_eq!(contours[0].ordinal, 0);
    assert_eq!(contours[1].ordinal, 1);
    assert_eq!(contours[0].points[0], DVec2::new(1.0, 3.0));
    assert_eq!(contours[1].points[0], DVec2::new(3.0, 1.0));
}

#[test]
fn rdp_removes_collinear_points_and_keeps_bends_beyond_tolerance() {
    let mut checkpoint = no_checkpoint();
    // Closed square with a midpoint on its top edge; tolerance 0.5 removes the
    // exactly collinear vertex but keeps every corner (perpendicular distance
    // ~2 from the opposite chord).
    let vertices = vec![(0_u32, 0_u32), (2, 0), (4, 0), (4, 4), (0, 4)];
    let simplified = simplify_loop::<()>(&vertices, 0.5, &mut checkpoint)
        .expect("simplify")
        .expect("four corners survive");
    assert_eq!(simplified.len(), 4);
    assert_eq!(
        simplified,
        vec![(0, 0), (4, 0), (4, 4), (0, 4)],
        "anchor is the lexicographically smallest vertex"
    );
    // A tolerance larger than the square's extent can collapse the loop.
    assert_eq!(
        simplify_loop::<()>(&vertices, 5.0, &mut checkpoint).unwrap(),
        None
    );
    // Zero tolerance still drops exactly collinear points (strict >).
    let zero = simplify_loop::<()>(&vertices, 0.0, &mut checkpoint).unwrap().unwrap();
    assert_eq!(zero.len(), 4);
    // A triangle whose third point is 1.0 px off the chord: tolerance 0.99
    // keeps it, tolerance 1.0 does not (strict greater-than distance test).
    let triangle = vec![(0_u32, 0_u32), (4, 0), (2, 1)];
    let kept = simplify_loop::<()>(&triangle, 0.99, &mut checkpoint).unwrap().unwrap();
    assert!(kept.contains(&(2, 1)));
    assert_eq!(
        simplify_loop::<()>(&triangle, 1.0, &mut checkpoint).unwrap(),
        None
    );
}

#[test]
fn trace_contours_simplify_with_grade_tolerance() {
    // A 1-pixel square whose sides are all unit length: tolerance 2 removes all
    // corners -> no contour at all after simplification.
    let mut high = vec![false; 9];
    high[4] = true;
    assert_eq!(trace(&high, 3, 3, 2.0).len(), 0);
    // A larger square survives a tolerance comparable to a pixel.
    let mut big = vec![false; 6 * 6];
    for y in 1..5 {
        for x in 1..5 {
            big[y * 6 + x] = true;
        }
    }
    let contours = trace(&big, 6, 6, 0.75);
    assert_eq!(contours.len(), 1);
    assert_eq!(contours[0].length, 16.0);
    assert_eq!(
        contours[0].points,
        vec![
            DVec2::new(1.0, 1.0),
            DVec2::new(5.0, 1.0),
            DVec2::new(5.0, 5.0),
            DVec2::new(1.0, 5.0)
        ]
    );
}

// ---------------------------------------------------------------------------
// Flattened mask shapes
// ---------------------------------------------------------------------------

fn rectangle(x: f32, y: f32, width: f32, height: f32) -> crate::MaskShape {
    crate::MaskShape::Rectangle { x, y, width, height, corner_radius: 0.0 }
}

#[test]
fn flatten_mask_shapes_uses_geometry_in_author_order_and_rejects_bad_geometry() {
    let width = 10;
    let height = 10;
    let masks = vec![
        rectangle(0.1, 0.2, 0.3, 0.4), // 1..=4 x 2..=6 px: 3+4+3+4 = 14
        rectangle(0.5, 0.5, 0.2, 0.2), // 5..=7 x 5..=7 px: 8
    ];
    let mut checkpoint = no_checkpoint();
    let contours = flatten_mask_contours::<()>(&masks, width, height, &mut checkpoint)
        .expect("well-formed masks flatten");
    assert_eq!(contours.len(), 2);
    assert_eq!(contours[0].ordinal, 0);
    assert_eq!(contours[1].ordinal, 1);
    assert!(contours[0].closed && contours[1].closed);
    assert!((contours[0].length - 14.0).abs() < 1.0e-4);
    assert!((contours[1].length - 8.0).abs() < 1.0e-4);
    let expected = [
        DVec2::new(1.0, 2.0),
        DVec2::new(4.0, 2.0),
        DVec2::new(4.0, 6.0),
        DVec2::new(1.0, 6.0),
    ];
    assert_eq!(contours[0].points.len(), expected.len());
    for (actual, expected) in contours[0].points.iter().zip(expected) {
        assert!(
            (actual.x - expected.x).abs() < 1.0e-4 && (actual.y - expected.y).abs() < 1.0e-4,
            "the f32-authored rectangle flattens to {actual:?}, expected {expected:?}"
        );
    }

    // No rasterization semantics: feather/opacity/expansion/invert are not
    // passed to the flattener at all; only shape geometry is read.
    let empty = flatten_mask_contours::<()>(&[], width, height, &mut checkpoint)
        .expect("zero masks is a valid empty result");
    assert!(empty.is_empty());

    // Author order controls ordinals even when a later mask sorts first.
    let reordered = vec![contours[1].points.clone(), contours[0].points.clone()];
    let _ = reordered;
    let swapped = vec![masks[1].clone(), masks[0].clone()];
    let swapped_contours =
        flatten_mask_contours::<()>(&swapped, width, height, &mut checkpoint).unwrap();
    assert_eq!(swapped_contours[0].ordinal, 0);
    assert!((swapped_contours[0].length - 8.0).abs() < 1.0e-4);
    assert_eq!(swapped_contours[1].ordinal, 1);
    assert!((swapped_contours[1].length - 14.0).abs() < 1.0e-4);

    let bad = vec![rectangle(0.0, 0.0, -1.0, 1.0)];
    let error = flatten_mask_contours::<()>(&bad, width, height, &mut checkpoint)
        .expect_err("negative rectangle width is rejected");
    assert!(matches!(
        error,
        ContourLightsControlledError::ContourLights(ContourLightsError::InvalidMaskGeometry(_))
    ));
}

// ---------------------------------------------------------------------------
// Scheduling, raster, compositing
// ---------------------------------------------------------------------------

fn square_contour(width_perimeter: f64, ordinal: usize) -> Contour {
    let half = width_perimeter / 4.0;
    make_contour(
        vec![
            DVec2::new(2.0, 2.0),
            DVec2::new(2.0 + half, 2.0),
            DVec2::new(2.0 + half, 2.0 + half),
            DVec2::new(2.0, 2.0 + half),
        ],
        true,
        ordinal,
    )
    .expect("square contour")
}

fn paint(
    contour: &Contour,
    width: usize,
    height: usize,
    grade: &ContourLightsGrade,
) -> Vec<[f32; 4]> {
    let input = zero_frame(width, height);
    let mut output = input.clone();
    let mut checkpoint = no_checkpoint();
    paint_contour(&mut output, width, height, contour, grade, &mut checkpoint)
        .expect("paint contour");
    output
}

#[test]
fn seeded_draws_are_deterministic_uniform_and_domain_separated() {
    let first = seeded_unit(7, 2, 3, CONTOUR_LIGHTS_SLOT_SALT);
    assert_eq!(first, seeded_unit(7, 2, 3, CONTOUR_LIGHTS_SLOT_SALT));
    assert!((0.0..1.0).contains(&first));
    assert_ne!(first, seeded_unit(8, 2, 3, CONTOUR_LIGHTS_SLOT_SALT));
    assert_ne!(first, seeded_unit(7, 1, 3, CONTOUR_LIGHTS_SLOT_SALT));
    assert_ne!(first, seeded_unit(7, 2, 4, CONTOUR_LIGHTS_SLOT_SALT));
    assert_ne!(first, seeded_unit(7, 2, 3, CONTOUR_LIGHTS_PHASE_SALT));
    let mut sum = 0.0;
    for index in 0..64 {
        let value = seeded_unit(1, 0, index, CONTOUR_LIGHTS_SLOT_SALT);
        assert!((0.0..1.0).contains(&value));
        sum += value;
    }
    let mean = sum / 64.0;
    assert!(
        (0.35..0.65).contains(&mean),
        "64 deterministic draws average near 0.5, got {mean}"
    );
}

#[test]
fn even_full_dashes_cover_a_ring_and_half_length_inks_less() {
    let width = 14;
    let height = 14;
    let contour = square_contour(32.0, 0);
    let full = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 8;
        s.dashes.length = 1.0;
        s.ink.width = 2.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
    });
    let output = paint(&contour, width, height, &full);
    let input = zero_frame(width, height);
    let inked = changed_pixels(&input, &output);
    assert!(inked > 0, "full even dashes ink the ring");
    // The far interior of the square is untouched by a boundary-only stroke.
    assert_eq!(output[6 * width + 6], [0.0, 0.0, 0.0, 1.0]);
    // Full-length even slots cover the whole ring: every boundary pixel centre
    // within half a stroke of the square has non-zero coverage.
    let side_center = 6 * width + 5; // (5.5, 6.5) is 1.5 px inside the left edge x=2
    assert_eq!(output[side_center], input[side_center]);

    let half = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 8;
        s.dashes.length = 0.5;
        s.ink.width = 2.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
    });
    let half_output = paint(&contour, width, height, &half);
    let half_inked = changed_pixels(&input, &half_output);
    assert!(half_inked > 0, "half-length dashes still ink");
    assert!(
        half_inked < inked,
        "half dashes ink fewer pixels than full dashes: {half_inked} vs {inked}"
    );
}

#[test]
fn short_contour_rule_skips_or_reduces_effective_segments() {
    let width = 14;
    let height = 14;
    let contour = square_contour(32.0, 0);
    let input = zero_frame(width, height);
    let skip = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 250; // mean slot 0.128 px < stroke width 2 px
        s.contours.if_shorter_contour = ContourLightsShortRule::Skip;
        s.ink.width = 2.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
    });
    let skipped = paint(&contour, width, height, &skip);
    assert_eq!(
        changed_pixels(&input, &skipped),
        0,
        "Skip leaves the frame exactly untouched"
    );

    let reduce = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 250;
        s.contours.if_shorter_contour = ContourLightsShortRule::Reduce;
        s.ink.width = 2.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
    });
    let reduced = paint(&contour, width, height, &reduce);
    assert!(
        changed_pixels(&input, &reduced) > 0,
        "Reduce uses floor(S / width) = 16 effective segments"
    );
}

#[test]
fn phase_jitter_random_seed_and_rotation_change_the_visible_geometry() {
    let width = 14;
    let height = 14;
    let contour = square_contour(32.0, 0);
    let base = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 2;
        s.dashes.length = 0.5;
        s.ink.width = 3.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
    });
    let base_output = paint(&contour, width, height, &base);
    let shifted = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 2;
        s.dashes.length = 0.5;
        s.ink.width = 3.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.dashes.path = 0.25;
    });
    let shifted_output = paint(&contour, width, height, &shifted);
    assert_ne!(base_output, shifted_output, "path shifts the dash phase");
    let wrapped = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 2;
        s.dashes.length = 0.5;
        s.ink.width = 3.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.dashes.path = 1.25;
    });
    assert_eq!(
        shifted_output,
        paint(&contour, width, height, &wrapped),
        "the phase is cyclic in turns"
    );

    let rotated = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 0.25;
        s.ink.width = 2.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.dashes.rotation = 90.0;
    });
    let unrotated = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 0.25;
        s.ink.width = 2.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
    });
    assert_ne!(
        paint(&contour, width, height, &rotated),
        paint(&contour, width, height, &unrotated),
        "rotation rotates the visible dash about its midpoint"
    );
    let full_turn = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 0.25;
        s.ink.width = 2.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.dashes.rotation = 360.0;
    });
    assert_eq!(
        paint(&contour, width, height, &full_turn),
        paint(&contour, width, height, &unrotated),
        "rotation is cyclic modulo 360 degrees"
    );

    // Random slots + jitter are deterministic for one seed and change when the
    // seed changes.
    let random = |seed: u32| {
        grade_with(|s| {
            s.dashes.segment_distribution = ContourLightsDistribution::Random;
            s.dashes.segments = 6;
            s.dashes.length = 0.6;
            s.dashes.random_phase = 1.0;
            s.dashes.random_seed = seed;
            s.ink.width = 2.0;
            s.ink.start_opacity = 1.0;
            s.ink.mid_opacity = 1.0;
            s.ink.end_opacity = 1.0;
        })
    };
    let first = paint(&contour, width, height, &random(3));
    assert_eq!(first, paint(&contour, width, height, &random(3)));
    assert_ne!(first, paint(&contour, width, height, &random(4)));
}

#[test]
fn hardness_changes_edge_coverage_from_soft_to_antialiased_hard() {
    let width = 10;
    let height = 10;
    let contour = square_contour(16.0, 0);
    let soft = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 1.0;
        s.ink.width = 4.0;
        s.ink.hardness = 0.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
    });
    let hard = grade_with(|s| {
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 1.0;
        s.ink.width = 4.0;
        s.ink.hardness = 1.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
    });
    let soft_output = paint(&contour, width, height, &soft);
    let hard_output = paint(&contour, width, height, &hard);
    let input = zero_frame(width, height);
    assert!(changed_pixels(&input, &soft_output) >= changed_pixels(&input, &hard_output));
    // Pixel (1.5, 2.5) has its centre 0.5 px outside the left edge x=2.
    // With radius 2 the soft profile gives 0.8 coverage; hardness=1
    // saturates inside its shorter antialias span.
    let probe = 2 * width + 1;
    assert!((f64::from(soft_output[probe][0]) - 0.8).abs() < 1.0e-6);
    assert!(hard_output[probe][0] > 0.99);
    // Pixel centre (3.5,0.5) is 1.5 px from the top edge y=2, inside the
    // radius. The soft profile gives 0.4 coverage, whereas hardness=1 uses
    // its short antialias span and saturates to full coverage.
    let far = 3; // row 0, column 3
    assert!(
        soft_output[far][0] > 0.0,
        "soft stroke reaches the far pixel"
    );
    assert!(
        soft_output[far][0] < 1.0,
        "soft edge coverage is gradual: {:?} vs hard {:?}",
        soft_output[far],
        hard_output[far]
    );
    assert_eq!(hard_output[far][0], 1.0, "hard stroke keeps a steep edge");
    assert!(hard_output[far][0] > soft_output[far][0]);
}

#[test]
fn composite_pixel_implements_all_four_blends_with_straight_alpha_source_over() {
    let destination = [0.2_f32, 0.3, 0.4, 0.5];
    let ink = [0.8_f64, 0.6, 0.4];
    let alpha = 0.5_f64;
    let da = 0.5_f64;
    let premultiplied = da * (1.0 - alpha);
    let out_alpha = alpha + premultiplied;
    let expected_rgb = |s: [f64; 3]| {
        [
            (s[0] * alpha + 0.2 * premultiplied) / out_alpha,
            (s[1] * alpha + 0.3 * premultiplied) / out_alpha,
            (s[2] * alpha + 0.4 * premultiplied) / out_alpha,
        ]
    };
    let cases = [
        (ContourLightsBlend::Normal, [ink[0], ink[1], ink[2]]),
        (
            ContourLightsBlend::Add,
            [0.2 + ink[0], 0.3 + ink[1], 0.4 + ink[2]],
        ),
        (
            ContourLightsBlend::Screen,
            [
                0.2 + ink[0] - 0.2 * ink[0],
                0.3 + ink[1] - 0.3 * ink[1],
                0.4 + ink[2] - 0.4 * ink[2],
            ],
        ),
        (
            ContourLightsBlend::Overlay,
            [2.0 * 0.2 * ink[0], 2.0 * 0.3 * ink[1], 2.0 * 0.4 * ink[2]],
        ),
    ];
    for (blend, source) in cases {
        let mut pixel = destination;
        composite_pixel(&mut pixel, ink, alpha, blend);
        let expected = expected_rgb(source);
        for channel in 0..3 {
            assert!(
                (f64::from(pixel[channel]) - expected[channel]).abs() < 1.0e-6,
                "{blend:?} channel {channel}: {} vs {}",
                pixel[channel],
                expected[channel]
            );
        }
        assert!(
            (f64::from(pixel[3]) - out_alpha).abs() < 1.0e-6,
            "straight alpha output for {blend:?}"
        );
    }

    // HDR ink is not clamped in RGB; alpha is clamped to [0,1].
    let mut transparent = [0.0_f32, 0.0, 0.0, 0.0];
    composite_pixel(
        &mut transparent,
        [5.0, -2.0, 0.5],
        1.0,
        ContourLightsBlend::Normal,
    );
    assert_eq!(transparent, [5.0, -2.0, 0.5, 1.0]);
    let mut low = [0.0_f32, 0.0, 0.0, 0.0];
    composite_pixel(&mut low, [1.0, 1.0, 1.0], 0.25, ContourLightsBlend::Add);
    assert_eq!(low[3], 0.25);
    let mut full = [0.25_f32, 0.5, 0.75, 1.0];
    composite_pixel(&mut full, [1.0, 1.0, 1.0], 1.0, ContourLightsBlend::Add);
    assert_eq!(full, [1.25, 1.5, 1.75, 1.0], "HDR add keeps values above 1");
}

#[test]
fn applying_a_dash_once_per_pixel_and_per_dash_profile_are_observed() {
    // A 3x3 high block has real interior pixels beyond the stroke's support.
    // Its left boundary lies at x=1; the pixel centre (0.5, 2.5) is 0.5 px away.
    let mut high = vec![false; 25];
    for y in 1..4 {
        for x in 1..4 {
            high[y * 5 + x] = true;
        }
    }
    let contours = trace(&high, 5, 5, 0.0);
    let uniform = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 1.0;
        s.ink.width = 1.0;
        s.ink.hardness = 0.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.ink.blend_mode = ContourLightsBlend::Normal;
    });
    let input = zero_frame(5, 5);
    let mut output = input.clone();
    let mut checkpoint = no_checkpoint();
    paint_contour(&mut output, 5, 5, &contours[0], &uniform, &mut checkpoint).unwrap();
    let centre = 2 * 5 + 2;
    assert_eq!(
        output[centre], input[centre],
        "the interior stays unchanged"
    );
    // A pixel straddling the boundary receives the ink exactly once: over
    // opaque black, straight-alpha Normal darkens yellow ink by its coverage.
    let edge = 2 * 5;
    let red = output[edge][0];
    assert!(
        (f64::from(red) - 0.5).abs() < 0.05,
        "partial coverage {red}"
    );
    assert!((f64::from(output[edge][1]) - 0.5).abs() < 0.05);
    assert_eq!(output[edge][2], 0.0);

    // The opacity profile changes the per-dash result: zero end opacity fades
    // the stroke toward the dash end.
    let fading = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 1.0;
        s.ink.width = 1.0;
        s.ink.hardness = 0.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 0.0;
        s.ink.blend_mode = ContourLightsBlend::Normal;
    });
    let mut faded = input.clone();
    paint_contour(&mut faded, 5, 5, &contours[0], &fading, &mut checkpoint).unwrap();
    assert_ne!(output, faded, "the end opacity fades the visible dash tail");
}

// ---------------------------------------------------------------------------
// Controlled execution: extents, identity, auxiliary, cancellation
// ---------------------------------------------------------------------------

#[test]
fn empty_extent_identity_and_invalid_buffers_are_precise() {
    let grade = grade();
    let mut checkpoint = no_checkpoint();
    let mut empty_output = Vec::new();
    assert!(
        !apply_contour_lights_f32_controlled::<()>(
            &mut empty_output,
            &[],
            0,
            4,
            None,
            &grade,
            &[],
            &mut checkpoint
        )
        .unwrap(),
        "an empty extent is a valid zero-size copy"
    );
    assert!(!apply_contour_lights_f32_controlled::<()>(
        &mut empty_output,
        &[],
        4,
        0,
        None,
        &grade,
        &[],
        &mut checkpoint
    )
    .unwrap());

    let input = zero_frame(2, 2);
    let mut too_short = vec![[0.0_f32; 4]; 3];
    assert!(matches!(
        apply_contour_lights_f32_controlled::<()>(
            &mut too_short,
            &input,
            2,
            2,
            None,
            &grade,
            &[],
            &mut checkpoint
        ),
        Err(ContourLightsControlledError::ContourLights(
            ContourLightsError::InvalidPixelBuffer
        ))
    ));
    let mut wrong_output = vec![[0.0_f32; 4]; 5];
    assert!(matches!(
        apply_contour_lights_f32_controlled::<()>(
            &mut wrong_output,
            &input,
            2,
            2,
            None,
            &grade,
            &[],
            &mut checkpoint
        ),
        Err(ContourLightsControlledError::ContourLights(
            ContourLightsError::InvalidPixelBuffer
        ))
    ));
    let mut nan_input = input.clone();
    nan_input[1][2] = f32::NAN;
    let mut output = input.clone();
    assert!(matches!(
        apply_contour_lights_f32_controlled::<()>(
            &mut output,
            &nan_input,
            2,
            2,
            None,
            &grade,
            &[],
            &mut checkpoint
        ),
        Err(ContourLightsControlledError::ContourLights(
            ContourLightsError::NonFiniteInput
        ))
    ));
    // Overlapping u32 pixel count is rejected before any allocation.
    let mut none = Vec::new();
    assert!(matches!(
        apply_contour_lights_f32_controlled::<()>(
            &mut none,
            &[],
            65_536,
            65_536,
            None,
            &grade,
            &[],
            &mut checkpoint
        ),
        Err(ContourLightsControlledError::ContourLights(
            ContourLightsError::ExtentOverflow
        ))
    ));

    // Identity grade copies input verbatim, including fractional/HDR values.
    let identity = grade_with(|s| s.dashes.length = 0.0);
    let hdr = vec![
        [1.5_f32, -0.25, 7.0, 0.75],
        [0.0_f32, 0.0, 0.0, 1.0],
        [3.0_f32, 0.5, -1.0, 0.1],
        [0.125_f32, 0.25, 0.5, 1.0],
    ];
    let mut output = vec![[-9.0_f32; 4]; 4];
    assert!(apply_contour_lights_f32_controlled::<()>(
        &mut output,
        &hdr,
        2,
        2,
        None,
        &identity,
        &[],
        &mut checkpoint
    )
    .unwrap());
    assert_eq!(output, hdr);
}

#[test]
fn unbound_image_mode_analyzes_the_canvas_and_never_requires_auxiliary() {
    let width = 5;
    let height = 5;
    let mut input = zero_frame(width, height);
    for y in 1..4 {
        for x in 1..4 {
            input[y * width + x] = [1.0, 1.0, 1.0, 1.0];
        }
    }
    let grade = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.threshold = 0.5;
        s.contours.tolerance = 0.0;
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 1.0;
        s.ink.width = 2.0;
        s.ink.hardness = 0.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.ink.blend_mode = ContourLightsBlend::Normal;
    });
    let mut output = input.clone();
    let mut checkpoint = no_checkpoint();
    assert!(apply_contour_lights_f32_controlled::<()>(
        &mut output,
        &input,
        width,
        height,
        None,
        &grade,
        &[],
        &mut checkpoint
    )
    .unwrap());
    let changed = changed_pixels(&input, &output);
    assert!(changed > 0, "the bright 3x3 block's boundary is stroked");
    let interior = output[2 * width + 2];
    assert_eq!(
        interior,
        input[2 * width + 2],
        "the block interior is not on its boundary"
    );
    let red = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.threshold = 90.0; // the 0.8 luminance block passes 90/255 = 0.353
        s.contours.tolerance = 0.0;
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 1.0;
        s.ink.width = 2.0;
        s.ink.hardness = 0.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.ink.blend_mode = ContourLightsBlend::Normal;
    });
    let mut red_output = input.clone();
    apply_contour_lights_f32_controlled::<()>(
        &mut red_output,
        &input,
        width,
        height,
        None,
        &red,
        &[],
        &mut checkpoint,
    )
    .unwrap();
    assert!(changed_pixels(&input, &red_output) > 0);
}

#[test]
fn bound_image_mode_requires_auxiliary_and_analyzes_it_instead_of_the_canvas() {
    let width = 5;
    let height = 5;
    let bound = asset_reference();
    let grade = grade_with(|s| {
        s.contours.input_layer = bound;
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.threshold = 0.5;
        s.contours.tolerance = 0.0;
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 1.0;
        s.ink.width = 2.0;
        s.ink.hardness = 0.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.ink.blend_mode = ContourLightsBlend::Normal;
    });
    let black = zero_frame(width, height);
    let mut output = black.clone();
    let mut checkpoint = no_checkpoint();
    assert!(matches!(
        apply_contour_lights_f32_controlled::<()>(
            &mut output,
            &black,
            width,
            height,
            None,
            &grade,
            &[],
            &mut checkpoint
        ),
        Err(ContourLightsControlledError::ContourLights(
            ContourLightsError::MissingAuxiliary
        ))
    ));

    // An all-bright auxiliary has a boundary on the outer frame edge; an
    // all-dark auxiliary has no contours, while the canvas itself stays black.
    let mut bright_aux = vec![[1.0_f32, 1.0, 1.0, 1.0]; width * height];
    bright_aux[0] = [0.0, 0.0, 0.0, 1.0]; // one low pixel makes an interior loop
    let mut from_bright = black.clone();
    apply_contour_lights_f32_controlled::<()>(
        &mut from_bright,
        &black,
        width,
        height,
        Some(&bright_aux),
        &grade,
        &[],
        &mut checkpoint,
    )
    .unwrap();
    assert!(
        changed_pixels(&black, &from_bright) > 0,
        "bound image mode strokes the auxiliary, not the canvas"
    );

    let dark_aux = vec![[0.0_f32, 0.0, 0.0, 1.0]; width * height];
    let mut from_dark = black.clone();
    apply_contour_lights_f32_controlled::<()>(
        &mut from_dark,
        &black,
        width,
        height,
        Some(&dark_aux),
        &grade,
        &[],
        &mut checkpoint,
    )
    .unwrap();
    assert_eq!(
        from_dark, black,
        "a dark auxiliary produces zero contours even if the canvas is bright"
    );

    // A wrong-sized auxiliary is rejected like a wrong-sized primary buffer.
    let mut short_aux = vec![[0.0_f32; 4]; 3];
    assert!(matches!(
        apply_contour_lights_f32_controlled::<()>(
            &mut output,
            &black,
            width,
            height,
            Some(&short_aux),
            &grade,
            &[],
            &mut checkpoint
        ),
        Err(ContourLightsControlledError::ContourLights(
            ContourLightsError::InvalidPixelBuffer
        ))
    ));
    let _ = &mut short_aux;
}

#[test]
fn mask_mode_ignores_auxiliary_and_analysis_and_empty_masks_are_exact_copy() {
    let width = 10;
    let height = 10;
    let masks = vec![rectangle(0.2, 0.2, 0.4, 0.4)];
    let grade = grade_with(|s| {
        s.contours.stroke = ContourLightsStrokeSource::MaskPaths;
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.threshold = 0.0;
        s.contours.invert_input = false;
        s.contours.preblur = 0.0;
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 4;
        s.dashes.length = 1.0;
        s.ink.width = 2.0;
        s.ink.hardness = 0.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.ink.blend_mode = ContourLightsBlend::Normal;
    });
    let black = vec![[0.0_f32; 4]; width * height];
    let mut output = black.clone();
    let mut checkpoint = no_checkpoint();
    apply_contour_lights_f32_controlled::<()>(
        &mut output,
        &black,
        width,
        height,
        None,
        &grade,
        &masks,
        &mut checkpoint,
    )
    .unwrap();
    assert!(
        changed_pixels(&black, &output) > 0,
        "the mask rectangle's path is stroked"
    );

    // Analysis comes from the shapes only: a different canvas, a supplied
    // auxiliary, and inverted/threshold-wild analysis controls change nothing.
    let bright = vec![[1.0_f32, 1.0, 1.0, 1.0]; width * height];
    let mut bright_canvas_output = black.clone();
    apply_contour_lights_f32_controlled::<()>(
        &mut bright_canvas_output,
        &bright,
        width,
        height,
        None,
        &grade,
        &masks,
        &mut checkpoint,
    )
    .unwrap();
    for index in 0..width * height {
        // Over opaque white, Normal-blended yellow ink leaves the blue
        // channel at 1 - coverage. Over transparent black, the output alpha
        // is that same coverage. Comparing them verifies the geometry came
        // from the mask shapes without consulting the bright canvas.
        let from_bright = 1.0 - f64::from(bright_canvas_output[index][2]);
        let from_shape = f64::from(output[index][3]);
        assert!(
            (from_bright - from_shape).abs() < 1.0e-5,
            "pixel {index}: bright canvas changed mask coverage: {from_bright} vs {from_shape}"
        );
    }

    let odd_analysis = grade_with(|s| {
        s.contours.stroke = ContourLightsStrokeSource::MaskPaths;
        s.contours.channel = ContourLightsChannel::Saturation;
        s.contours.threshold = 255.0;
        s.contours.invert_input = true;
        s.contours.preblur = 7.0;
        s.contours.tolerance = 5.0;
        s.contours.if_layer_size_differs = ContourLightsSizeFit::CenterCrop;
        s.contours.input_layer = asset_reference();
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 4;
        s.dashes.length = 1.0;
        s.ink.width = 2.0;
        s.ink.hardness = 0.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.ink.blend_mode = ContourLightsBlend::Normal;
    });
    let mut odd_output = black.clone();
    apply_contour_lights_f32_controlled::<()>(
        &mut odd_output,
        &black,
        width,
        height,
        Some(&bright),
        &odd_analysis,
        &masks,
        &mut checkpoint,
    )
    .unwrap();
    assert_eq!(
        odd_output, output,
        "mask mode ignores input, auxiliary, and analysis-only controls"
    );

    // Zero enabled masks: no strokes, exact copy even with a drawable grade.
    let mut no_masks = black.clone();
    no_masks[0] = [0.25, -1.0, 2.0, 0.75];
    let mut untouched = no_masks.clone();
    let nonzero_input = vec![[0.25_f32, -1.0, 2.0, 0.75]; width * height];
    apply_contour_lights_f32_controlled::<()>(
        &mut untouched,
        &nonzero_input,
        width,
        height,
        None,
        &grade,
        &[],
        &mut checkpoint,
    )
    .unwrap();
    assert_eq!(untouched, nonzero_input);
}

#[test]
fn auxiliary_sampling_distinguishes_stretch_from_center_crop_with_transparent_borders() {
    // Auxiliary raster 4x2, primary 2x4 (same aspect mismatch, transposed).
    // Raster pixels: left half red, right half blue, all opaque.
    let aux_width: usize = 4;
    let aux_height: usize = 2;
    let mut raster = vec![[0.0_f32; 4]; aux_width * aux_height];
    for y in 0..aux_height {
        for x in 0..aux_width {
            raster[y * aux_width + x] = if x < 2 {
                [1.0, 0.0, 0.0, 1.0]
            } else {
                [0.0, 0.0, 1.0, 1.0]
            };
        }
    }
    let primary_width: usize = 2;
    let primary_height: usize = 4;
    let format = crate::EffectValueFormat::new(
        crate::EffectWorkingPrecision::Float32,
        crate::EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let aux_slice = raster.as_slice();
    let view = crate::EffectFloatFrameView::new(
        crate::EffectFrameExtent::new(aux_width as u32, aux_height as u32),
        format,
        ImageSampling::UNIT_SQUARE,
        aux_slice,
    );
    let frame = crate::AuxiliaryFloatFrame::new(view, crate::AuxiliaryPolicy::MATCH_PRIMARY);
    let stretch = crate::AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP;
    let crop = crate::AuxiliarySampling::new(
        crate::AuxiliaryCoordinateMapping::FrameTransform,
        crate::AuxiliaryFilter::Linear,
        crate::AuxiliaryOutOfBounds::Transparent,
    );
    let sample_stretch = |uv: [f32; 2]| sample_auxiliary_f32(frame, uv, stretch);
    let sample_crop = |uv: [f32; 2]| sample_auxiliary_f32(frame, uv, crop);
    // The raw sampler does not know the frame size: stretch/clamp and
    // transparent border differ only once uv leaves [0,1]^2. CenterCrop's
    // aspect-fit is applied by execute_contour_lights_auxiliary_controlled below.
    let outside = [1.5_f32, 0.5];
    let stretched = sample_stretch(outside);
    assert!(stretched[3] > 0.5, "stretch clamps outside uv to the edge");
    let cropped = sample_crop(outside);
    assert_eq!(
        cropped[3], 0.0,
        "center crop pads outside the fitted raster with transparency"
    );
    // Both at the centre sample a fully opaque region; stretch crosses the
    // red/blue seam horizontally as the raster does.
    let left = sample_stretch([0.25, 0.5]);
    let right = sample_stretch([0.75, 0.5]);
    assert!(
        left[0] > 0.5 && left[2] < 0.5,
        "stretch left is red: {left:?}"
    );
    assert!(
        right[2] > 0.5 && right[0] < 0.5,
        "stretch right is blue: {right:?}"
    );
    let centre_crop = sample_crop([0.5, 0.25]);
    assert!(centre_crop[3] > 0.5, "centre of the crop is opaque");
    // Sampling at the primary pixel centres through the auxiliary entry point
    // keeps the canvas untouched where no contours are produced.
    let mut pixels = zero_frame(primary_width, primary_height);
    let before = pixels.clone();
    let grade = grade_with(|s| {
        s.contours.input_layer = asset_reference();
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.threshold = 1.0;
        s.contours.tolerance = 0.0;
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 1.0;
        s.ink.width = 2.0;
        s.ink.hardness = 0.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.ink.blend_mode = ContourLightsBlend::Normal;
    });
    let mut checkpoint = no_checkpoint();
    execute_contour_lights_auxiliary_controlled::<()>(
        &mut pixels,
        primary_width,
        primary_height,
        frame,
        stretch,
        &grade,
        &mut checkpoint,
    )
    .expect("auxiliary dispatch");
    assert!(
        pixels != before,
        "stretch reads the red auxiliary half and generates a contour"
    );
    // CenterCrop fits the 4x2 reference into the 2x4 primary by width. Both
    // primary column centres then map outside the fitted raster (uv -0.5 and
    // 1.5 horizontally), return transparent, and generate no contour.
    let crop_grade = grade_with(|s| {
        s.contours.input_layer = asset_reference();
        s.contours.if_layer_size_differs = ContourLightsSizeFit::CenterCrop;
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.threshold = 1.0;
        s.contours.tolerance = 0.0;
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 1;
        s.dashes.length = 1.0;
        s.ink.width = 2.0;
        s.ink.hardness = 0.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
        s.ink.blend_mode = ContourLightsBlend::Normal;
    });
    let mut cropped_pixels = before.clone();
    execute_contour_lights_auxiliary_controlled::<()>(
        &mut cropped_pixels,
        primary_width,
        primary_height,
        frame,
        crop,
        &crop_grade,
        &mut checkpoint,
    )
    .expect("cropped auxiliary dispatch");
    assert_eq!(
        cropped_pixels, before,
        "center crop pads outside the fitted raster and leaves no contour"
    );
}

#[test]
fn cancellation_propagates_and_execute_leaves_no_partial_output() {
    struct Cancel;
    let width = 6;
    let height = 6;
    let mut input = zero_frame(width, height);
    for y in 0..height {
        for x in 0..width {
            if x == 2 || y == 2 {
                input[y * width + x] = [1.0, 1.0, 1.0, 1.0];
            }
        }
    }
    let grade = grade_with(|s| {
        s.contours.channel = ContourLightsChannel::Red;
        s.contours.threshold = 0.5;
        s.contours.tolerance = 0.0;
        s.dashes.segment_distribution = ContourLightsDistribution::Even;
        s.dashes.segments = 4;
        s.dashes.length = 1.0;
        s.ink.width = 2.0;
        s.ink.hardness = 0.0;
        s.ink.start_opacity = 1.0;
        s.ink.mid_opacity = 1.0;
        s.ink.end_opacity = 1.0;
    });
    // Sanity: the successful staged run changes pixels.
    let mut success = input.clone();
    let mut checkpoint = no_checkpoint();
    execute_contour_lights_f32_controlled::<()>(
        &mut success,
        width,
        height,
        None,
        &grade,
        &[],
        &mut checkpoint,
    )
    .unwrap();
    assert_ne!(success, input);

    // Cancel at the second checkpoint: the caller's pixels stay bit-identical.
    let mut cancelled = input.clone();
    let mut calls = 0usize;
    let mut cancel = || {
        calls += 1;
        if calls >= 2 {
            Err(Cancel)
        } else {
            Ok(())
        }
    };
    let error = execute_contour_lights_f32_controlled(
        &mut cancelled,
        width,
        height,
        None,
        &grade,
        &[],
        &mut cancel,
    )
    .expect_err("cancellation must propagate");
    assert!(matches!(
        error,
        ContourLightsControlledError::Checkpoint(Cancel)
    ));
    assert_eq!(cancelled, input, "an error never publishes a partial frame");
    assert!(calls >= 2);

    // Cancel at the very first checkpoint: same atomic guarantee.
    let mut immediate = input.clone();
    let mut always = || Err(Cancel);
    let error = execute_contour_lights_f32_controlled(
        &mut immediate,
        width,
        height,
        None,
        &grade,
        &[],
        &mut always,
    )
    .expect_err("immediate cancellation");
    assert!(matches!(
        error,
        ContourLightsControlledError::Checkpoint(Cancel)
    ));
    assert_eq!(immediate, input);

    // The checkpoint is exercised repeatedly during real work, not only once.
    let mut calls = 0usize;
    let mut counting = || {
        calls += 1;
        Ok::<(), ()>(())
    };
    let mut counted = input.clone();
    execute_contour_lights_f32_controlled::<()>(
        &mut counted,
        width,
        height,
        None,
        &grade,
        &[],
        &mut counting,
    )
    .unwrap();
    assert!(
        calls > 3,
        "checkpoints are polled through the pipeline: {calls}"
    );
}

#[test]
fn complex_default_grade_smoke_on_a_gradient_frame() {
    let width = 16;
    let height = 16;
    let mut input = zero_frame(width, height);
    for y in 0..height {
        for x in 0..width {
            let value = if (2..12).contains(&x) && (3..11).contains(&y) && (x + y) % 7 != 0 {
                1.0_f32
            } else {
                0.0_f32
            };
            input[y * width + x] = [value, value, value, 1.0];
        }
    }
    let grade = grade();
    let mut output = input.clone();
    let mut checkpoint = no_checkpoint();
    apply_contour_lights_f32_controlled::<()>(
        &mut output,
        &input,
        width,
        height,
        None,
        &grade,
        &[],
        &mut checkpoint,
    )
    .expect("default grade smoke");
    assert_eq!(output.len(), input.len());
    assert!(
        changed_pixels(&input, &output) > 0,
        "the default grade inks"
    );
    assert!(
        output.iter().all(|pixel| pixel.iter().all(|c| c.is_finite())),
        "output stays finite"
    );
}

// ---------------------------------------------------------------------------
// Graph-level wiring
// ---------------------------------------------------------------------------

fn mutate(effect: &mut crate::EffectNode, parameter: &str, value: PropertyValue) {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: crate::EffectType::ContourLights.property_path(parameter),
            value,
        })
        .expect("valid authored value");
}

fn contour_lights_nodes(graph: &crate::CompiledEffectGraph) -> Vec<&crate::EffectGraphNode> {
    graph
        .graph()
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                crate::EffectGraphNodeKind::UnaryEffect {
                    op: crate::EffectRenderOp::ContourLights { .. },
                    ..
                } | crate::EffectGraphNodeKind::AuxiliaryEffect {
                    op: crate::EffectRenderOp::ContourLights { .. },
                    ..
                } | crate::EffectGraphNodeKind::DomainEffect {
                    op: crate::EffectRenderOp::ContourLights { .. },
                    ..
                }
            )
        })
        .collect()
}

#[test]
fn graph_default_contour_lights_node_is_admitted_cpu_f32_only() {
    let effect = crate::instantiate_effect_node(crate::EffectType::ContourLights).unwrap();
    let definition = crate::effect_definition(&crate::EffectType::ContourLights)
        .expect("ContourLights has a registered builtin definition");
    let contract = definition.execution_contract();
    assert_eq!(
        contract.execution_modes,
        crate::EffectExecutionModes::CPU_F32,
        "ContourLights v1 is CPU Float32 only"
    );
    let program =
        crate::PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
            .expect("the default program prepares");
    let compiled = program.evaluate(TimelineTime::ZERO).unwrap();
    let nodes = contour_lights_nodes(&compiled);
    assert_eq!(
        nodes.len(),
        1,
        "the default grade emits exactly one ContourLights node"
    );
    let node = nodes[0];
    assert_eq!(
        compiled.node_execution_modes(node.id),
        Some(crate::EffectExecutionModes::CPU_F32),
        "the compiled node admits only CPU Float32"
    );
    assert!(matches!(
        crate::lower_effect_graph_to_gpu_pipeline(&compiled),
        Err(crate::EffectGpuPlanBlocker::NodeExecutionModeNotAdmitted {node_id,..}) if node_id==node.id
    ));
    assert!(
        compiled.auxiliary_inputs().is_empty(),
        "an unbound default needs no auxiliary slots"
    );
    let op = crate::EffectRenderOp::ContourLights { grade: grade(), masks: Vec::new().into() };
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 2);
    let is_identity = compiled.graph().is_identity();
    assert!(!is_identity);
    match &node.kind {
        crate::EffectGraphNodeKind::UnaryEffect {
            op: crate::EffectRenderOp::ContourLights { grade: compiled_grade, masks },
            ..
        } => {
            assert_eq!(*compiled_grade, grade());
            assert!(masks.is_empty());
        }
        other => panic!("unexpected ContourLights node kind: {other:?}"),
    }
}

#[test]
fn graph_identity_grade_and_disabled_mask_build_no_contour_lights_node() {
    let mut effect = crate::instantiate_effect_node(crate::EffectType::ContourLights).unwrap();
    mutate(&mut effect, "length", PropertyValue::Double(0.0));
    let program =
        crate::PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
            .unwrap();
    let compiled = program.evaluate(TimelineTime::ZERO).unwrap();
    assert!(
        contour_lights_nodes(&compiled).is_empty(),
        "identity length removes the node"
    );
    assert!(compiled.graph().is_identity());

    // Mask mode with an enabled mask still compiles; disabling that mask
    // leaves no ContourLights node and an identity graph.
    let mut effect = crate::instantiate_effect_node(crate::EffectType::ContourLights).unwrap();
    mutate(&mut effect, "stroke", PropertyValue::Enum("2".to_owned()));
    let mut mask = crate::MaskComponent::new(
        "path".to_owned(),
        crate::MaskEvaluation {
            shape: rectangle(0.25, 0.25, 0.5, 0.5),
            ..Default::default()
        },
    );
    mask.participation = mondrian_core::mask_data::MaskParticipation::EffectOnly;
    let program = crate::PreparedEffectProgram::prepare(
        std::slice::from_ref(&effect),
        std::slice::from_ref(&mask),
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let compiled = program.evaluate(TimelineTime::ZERO).unwrap();
    assert_eq!(contour_lights_nodes(&compiled).len(), 1);
    mask.enabled = false;
    let disabled_program =
        crate::PreparedEffectProgram::prepare(&[effect], &[mask], WorkingColorSpace::LinearRec709)
            .unwrap();
    let disabled = disabled_program.evaluate(TimelineTime::ZERO).unwrap();
    assert!(
        contour_lights_nodes(&disabled).is_empty(),
        "a zero-enabled-mask stack contributes no node"
    );
    assert!(disabled.graph().is_identity());
}

#[test]
fn graph_bound_input_layer_adds_an_auxiliary_contour_lights_stage_and_mask_mode_ignores_aux() {
    let mut effect = crate::instantiate_effect_node(crate::EffectType::ContourLights).unwrap();
    let reference = asset_reference();
    mutate(
        &mut effect,
        "input_layer",
        PropertyValue::VisualSource(reference),
    );
    let program = crate::PreparedEffectProgram::prepare(
        std::slice::from_ref(&effect),
        &[],
        WorkingColorSpace::LinearRec709,
    )
    .expect("a bound image-mode program prepares");
    let compiled = program.evaluate(TimelineTime::ZERO).unwrap();
    let nodes = contour_lights_nodes(&compiled);
    assert_eq!(nodes.len(), 1);
    assert!(
        matches!(
            &nodes[0].kind,
            crate::EffectGraphNodeKind::AuxiliaryEffect {
                op: crate::EffectRenderOp::ContourLights { .. },
                ..
            }
        ),
        "a bound image-mode ContourLights node consumes an auxiliary input"
    );
    assert!(
        !compiled.auxiliary_inputs().is_empty(),
        "the graph declares the auxiliary slot that must be supplied"
    );
    assert!(
        compiled.auxiliary_source_bindings().next().is_some(),
        "the bound authored reference keeps its source binding"
    );

    assert_eq!(
        compiled.node_execution_modes(nodes[0].id),
        Some(crate::EffectExecutionModes::CPU_F32)
    );
    assert!(matches!(
        crate::lower_effect_graph_to_gpu_pipeline(&compiled),
        Err(crate::EffectGpuPlanBlocker::NodeExecutionModeNotAdmitted{node_id,..}) if node_id==nodes[0].id
    ));

    if let crate::EffectGraphNodeKind::AuxiliaryEffect { op, .. } = &nodes[0].kind {
        assert_eq!(crate::render_op_auxiliary_scratch_frames(op), 1);
    }

    // Mask mode never binds the auxiliary: the same bound reference produces a
    // plain unary node and no auxiliary slot.
    mutate(&mut effect, "stroke", PropertyValue::Enum("2".to_owned()));
    let mask = crate::MaskComponent::new(
        "path".to_owned(),
        crate::MaskEvaluation {
            shape: rectangle(0.25, 0.25, 0.5, 0.5),
            ..Default::default()
        },
    );
    let mask_program = crate::PreparedEffectProgram::prepare(
        std::slice::from_ref(&effect),
        std::slice::from_ref(&mask),
        WorkingColorSpace::LinearRec709,
    )
    .expect("mask mode ignores the bound reference");
    let compiled = mask_program.evaluate(TimelineTime::ZERO).unwrap();
    let nodes = contour_lights_nodes(&compiled);
    assert_eq!(nodes.len(), 1);
    assert!(
        matches!(
            &nodes[0].kind,
            crate::EffectGraphNodeKind::UnaryEffect {
                op: crate::EffectRenderOp::ContourLights { .. },
                ..
            }
        ),
        "mask mode is a plain unary stroke node"
    );
    assert!(
        compiled.auxiliary_inputs().is_empty(),
        "mask mode must not create an auxiliary dependency"
    );

    // In image mode the shape geometry does not enter the op at all.
    mutate(&mut effect, "stroke", PropertyValue::Enum("1".to_owned()));
    let image_program = crate::PreparedEffectProgram::prepare(
        std::slice::from_ref(&effect),
        std::slice::from_ref(&mask),
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let compiled = image_program.evaluate(TimelineTime::ZERO).unwrap();
    match &contour_lights_nodes(&compiled)[0].kind {
        crate::EffectGraphNodeKind::AuxiliaryEffect {
            op: crate::EffectRenderOp::ContourLights { masks, .. },
            ..
        } => assert!(masks.is_empty(), "image mode never forwards mask shapes"),
        other => panic!("unexpected image node: {other:?}"),
    }
}

#[test]
fn graph_mask_mode_forwards_enabled_shape_geometry_in_author_order() {
    let mut effect = crate::instantiate_effect_node(crate::EffectType::ContourLights).unwrap();
    mutate(&mut effect, "stroke", PropertyValue::Enum("2".to_owned()));
    let mut first = crate::MaskComponent::new(
        "first".to_owned(),
        crate::MaskEvaluation {
            shape: rectangle(0.1, 0.2, 0.3, 0.4),
            ..Default::default()
        },
    );
    first.participation = mondrian_core::mask_data::MaskParticipation::EffectOnly;
    let mut second = crate::MaskComponent::new(
        "second".to_owned(),
        crate::MaskEvaluation {
            shape: rectangle(0.5, 0.5, 0.2, 0.2),
            feather: 12.0,
            opacity: 0.3,
            expansion: 5.0,
            invert: true,
            ..Default::default()
        },
    );
    second.participation = mondrian_core::mask_data::MaskParticipation::EffectOnly;
    let program = crate::PreparedEffectProgram::prepare(
        &[effect.clone()],
        &[first.clone(), second.clone()],
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let compiled = program.evaluate(TimelineTime::ZERO).unwrap();
    let nodes = contour_lights_nodes(&compiled);
    assert_eq!(nodes.len(), 1);
    let crate::EffectGraphNodeKind::UnaryEffect {
        op: op @ crate::EffectRenderOp::ContourLights { masks, .. },
        ..
    } = &nodes[0].kind
    else {
        panic!("mask mode must emit a unary ContourLights node");
    };
    assert_eq!(masks.len(), 2, "both enabled masks are forwarded");
    let modes = crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32);
    assert_eq!(compiled.node_execution_modes(nodes[0].id), Some(modes));
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(op), 1);
    let plan = crate::lower_effect_graph_to_gpu_pipeline(&compiled).expect("native path");
    assert!(matches!(
        plan.stages(),
        [crate::EffectGpuStage::Spatial {
            pass: crate::EffectGpuSpatialPass::ContourLightsPath { masks: actual, .. },
            node_id,
        }] if *node_id == nodes[0].id && actual == masks
    ));
    assert_eq!(
        masks.as_ref(),
        &[rectangle(0.1, 0.2, 0.3, 0.4), rectangle(0.5, 0.5, 0.2, 0.2)][..],
        "author order and raw shape geometry are preserved"
    );

    // Reversing the authored mask order reverses the forwarded geometries.
    let reversed_program = crate::PreparedEffectProgram::prepare(
        &[effect],
        &[second.clone(), first.clone()],
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let reversed = reversed_program.evaluate(TimelineTime::ZERO).unwrap();
    let crate::EffectGraphNodeKind::UnaryEffect {
        op: crate::EffectRenderOp::ContourLights { masks, .. },
        ..
    } = &contour_lights_nodes(&reversed)[0].kind
    else {
        panic!("mask mode must emit a unary ContourLights node");
    };
    assert_eq!(masks.len(), 2);
    assert_eq!(
        masks.as_ref(),
        &[rectangle(0.5, 0.5, 0.2, 0.2), rectangle(0.1, 0.2, 0.3, 0.4)][..]
    );
}

#[test]
fn graph_rejects_typed_author_errors_as_invalid_author_state() {
    use serde_json::json;

    fn overwrite_static_value(
        value: &mut serde_json::Value,
        suffix: &str,
        replacement: serde_json::Value,
    ) {
        match value {
            serde_json::Value::Object(object) => {
                let matches = object
                    .get("descriptor")
                    .and_then(|descriptor| descriptor.get("path"))
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|path| path.ends_with(suffix));
                if matches && object.contains_key("static_value") {
                    object.insert("static_value".to_owned(), replacement);
                    return;
                }
                for nested in object.values_mut() {
                    overwrite_static_value(nested, suffix, replacement.clone());
                }
            }
            serde_json::Value::Array(items) => {
                for nested in items {
                    overwrite_static_value(nested, suffix, replacement.clone());
                }
            }
            _ => {}
        }
    }

    let cases: [(&str, serde_json::Value); 6] = [
        ("contour_lights.segments", json!({"Int": 0})),
        ("contour_lights.segments", json!({"Int": 251})),
        ("contour_lights.width", json!({"Double": 100.5})),
        ("contour_lights.channel", json!({"Enum": "99".to_owned()})),
        ("contour_lights.threshold", json!({"Bool": true})),
        ("contour_lights.stroke", json!({"Enum": "mask".to_owned()})),
    ];
    for (suffix, replacement) in cases {
        let effect = crate::instantiate_effect_node(crate::EffectType::ContourLights).unwrap();
        let effect_id = effect.id;
        let mut document = serde_json::to_value(&effect).expect("serialize the effect node");
        overwrite_static_value(&mut document, suffix, replacement);
        let tampered: crate::EffectNode =
            serde_json::from_value(document).expect("reopen the tampered author state");
        let error = crate::PreparedEffectProgram::prepare(
            &[tampered],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect_err("invalid authored state must fail graph building");
        match error {
            crate::EffectGraphBuildError::InvalidAuthorState {
                effect_key,
                effect_id: reported,
                reason,
            } => {
                assert_eq!(effect_key, "builtin.contour_lights");
                assert_eq!(reported, effect_id);
                assert!(!reason.is_empty());
            }
            other => panic!("expected InvalidAuthorState for {suffix}, got {other:?}"),
        }
    }
}

#[test]
fn graph_serialization_round_trip_preserves_contour_lights_authored_state() {
    let mut effect = crate::instantiate_effect_node(crate::EffectType::ContourLights).unwrap();
    mutate(&mut effect, "threshold", PropertyValue::Double(77.0));
    mutate(&mut effect, "stroke", PropertyValue::Enum("2".to_owned()));
    mutate(
        &mut effect,
        "blend_mode",
        PropertyValue::Enum("4".to_owned()),
    );
    mutate(
        &mut effect,
        "color",
        PropertyValue::Color(Color { r: 0.25, g: 0.5, b: 0.75, a: 0.125 }),
    );
    mutate(&mut effect, "rotation", PropertyValue::Double(-90.0));
    let wire = serde_json::to_string(&effect).expect("serialize ContourLights");
    let restored: crate::EffectNode =
        serde_json::from_str(&wire).expect("deserialize ContourLights");
    assert_eq!(restored, effect);
    let mut mask = crate::MaskComponent::new(
        "path".to_owned(),
        crate::MaskEvaluation {
            shape: rectangle(0.25, 0.25, 0.5, 0.5),
            ..Default::default()
        },
    );
    mask.participation = mondrian_core::mask_data::MaskParticipation::EffectOnly;
    let program = crate::PreparedEffectProgram::prepare(
        &[restored],
        std::slice::from_ref(&mask),
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let compiled = program.evaluate(TimelineTime::ZERO).unwrap();
    let nodes = contour_lights_nodes(&compiled);
    assert_eq!(nodes.len(), 1);
    let crate::EffectGraphNodeKind::UnaryEffect {
        op: crate::EffectRenderOp::ContourLights { grade, .. },
        ..
    } = &nodes[0].kind
    else {
        panic!("mask stroke mode emits a unary ContourLights node");
    };
    assert_eq!(grade.threshold(), 77.0);
    assert_eq!(grade.blend_mode(), ContourLightsBlend::Overlay);
    assert_eq!(grade.rotation(), -90.0);
    assert_eq!(
        grade.ink_rgb(),
        [0.25_f64, 0.5, 0.75],
        "the alpha slot is ignored"
    );
    assert_eq!(grade.stroke(), ContourLightsStrokeSource::MaskPaths);
}

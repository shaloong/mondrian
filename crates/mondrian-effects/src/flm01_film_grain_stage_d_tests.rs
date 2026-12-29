//! FLM-01 Film Grain Stage D: the clean-room 14-option `preset` menu and the
//! viewer-only preview-region controls (`view`, `preview_center`,
//! `preview_width`, `preview_height`, `preview_border`,
//! `preview_border_color`).
//!
//! Stage D is additive on the existing CPU-only `FilmGrain` op:
//!
//! * the complete fresh bag is 51 descriptors (legacy 2 + Stage A/B 31 + Stage
//!   C 11 + Stage D 7); preserved 33-property Stage-A/B and 44-property
//!   Stage-C bags stay valid, and legacy subsets keep the old `Grain { amount }`
//!   op (hash 5 / shape 6);
//! * `preset = none` takes the exact neutral fast path (Stage-C pixels and hash
//!   bytes are unchanged); each of the thirteen Mondrian clean-room stock
//!   profiles scales the existing lattice kernel through `intensity_gain`,
//!   per-channel `strength_gain`, `size_gain` and `pattern_salt`;
//! * `view = final` (the default) validates and then ignores all five preview
//!   region values; only `view = preview` emits the existing generic
//!   `PreviewWindow` node (after any Stage C `MatteMix`), so Final Output
//!   pixels and graph identity are untouched by the viewer-only controls.
//!
//! These tests pin the disclosed Mondrian product contract; they are **not**
//! an Adobe/Resolve pixel-parity claim (the stock profile table is
//! Mondrian-authored, not Adobe `.grain` data) and add no GPU claim.
//! `FilmGrain` stays CPU Float32 / tag 197. True Match Grain source matching
//! remains outside the 46 rows and is still uncovered.

use std::collections::BTreeSet;
use std::hash::Hasher;
use std::sync::Arc;

use crate::noise::{
    noise_hash, noise_sample, NOISE_SALT_BLUE, NOISE_SALT_GREEN, NOISE_SALT_LUMINANCE,
    NOISE_SALT_RED,
};
use crate::*;
use mondrian_core::{
    AssetId, Color, ColorFrameAlpha, ImageSampling, ParameterUnit, PropertyValue,
    PropertyValueType, Rational, SampleAspectRatio, TimelineTime, TimelineTimeRange,
    VisualSourceReference, VisualSourceRetime, WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("time")
}

fn path(parameter: &str) -> String {
    EffectType::Grain.property_path(parameter)
}

fn id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::Grain.parameter_id(parameter).expect("Grain parameter id")
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}

fn boolean(value: bool) -> PropertyValue {
    PropertyValue::Bool(value)
}

fn menu(key: &str) -> PropertyValue {
    PropertyValue::Enum(key.to_owned())
}

fn vec2(x: f32, y: f32) -> PropertyValue {
    PropertyValue::Vec2(glam::Vec2::new(x, y))
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> PropertyValue {
    PropertyValue::Color(Color { r, g, b, a })
}

fn fresh_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::Grain);
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .unwrap_or_else(|_| panic!("set fresh Grain parameter {parameter}"));
    }
    effect
}

fn legacy_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::Grain);
    effect.properties = crate::effect::legacy_grain_properties();
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .expect("set legacy Grain parameter");
    }
    effect
}

/// Removes the seven Stage D descriptors, producing the preserved 44-property
/// Stage-C bag while keeping the exact stored authoring paths (including the
/// namespaced paths of a placed clip).
fn strip_stage_d(effect: &EffectNode) -> EffectNode {
    let mut value = serde_json::to_value(effect).expect("serialize Grain");
    let bag = value["properties"]["properties"].as_object_mut().expect("property map");
    for parameter in FILM_GRAIN_STAGE_D_PARAMETER_IDS {
        let expected = id(parameter);
        let stored_path = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &expected)
            .map(|(path, _)| path)
            .unwrap_or_else(|| panic!("stored Stage D path for {parameter}"));
        assert!(
            bag.remove(stored_path).is_some(),
            "remove stored Stage D {parameter}"
        );
    }
    serde_json::from_value(value).expect("deserialize Stage-C bag")
}

/// Removes the eleven Stage C descriptors from an already Stage-C-only bag,
/// producing the preserved 33-property Stage-A/B bag.
fn strip_stage_c(effect: &EffectNode) -> EffectNode {
    let mut value = serde_json::to_value(effect).expect("serialize Stage-C Grain");
    let bag = value["properties"]["properties"].as_object_mut().expect("property map");
    for parameter in FILM_GRAIN_STAGE_C_PARAMETER_IDS {
        let expected = id(parameter);
        let stored_path = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &expected)
            .map(|(path, _)| path)
            .unwrap_or_else(|| panic!("stored Stage C path for {parameter}"));
        assert!(
            bag.remove(stored_path).is_some(),
            "remove stored Stage C {parameter}"
        );
    }
    serde_json::from_value(value).expect("deserialize Stage-A/B bag")
}

fn stage_c_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    strip_stage_d(&fresh_node(params))
}

fn stage_ab_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    strip_stage_c(&stage_c_node(params))
}

fn remove(effect: &EffectNode, parameter: &str) -> EffectNode {
    let mut value = serde_json::to_value(effect).expect("serialize effect");
    let bag = value["properties"]["properties"].as_object_mut().expect("property map");
    assert!(
        bag.remove(path(parameter).as_str()).is_some(),
        "missing {parameter}"
    );
    serde_json::from_value(value).expect("deserialize partial effect")
}

/// Replaces the stored static value of one property via JSON so a wrong value
/// type can be exercised without the typed setter's own validation.
fn replace(effect: &EffectNode, parameter: &str, value: serde_json::Value) -> EffectNode {
    let mut serialized = serde_json::to_value(effect).expect("serialize effect");
    let property = serialized["properties"]["properties"]
        .as_object_mut()
        .expect("property map")
        .get_mut(path(parameter).as_str())
        .expect("property path")
        .as_object_mut()
        .expect("property object");
    property.insert("static_value".into(), value);
    serde_json::from_value(serialized).expect("deserialize replacement effect")
}

/// Adds a bogus stored property copying the legacy `amount` descriptor, so the
/// bag is both non-canonical and has a duplicate parameter identity.
fn with_extra_key(effect: &EffectNode) -> EffectNode {
    let mut value = serde_json::to_value(effect).expect("serialize effect");
    let amount = value["properties"]["properties"][path("amount")].clone();
    value["properties"]["properties"]
        .as_object_mut()
        .expect("property object")
        .insert(path("bogus"), amount);
    serde_json::from_value(value).expect("deserialize extra-key effect")
}

/// Inserts one fresh Stage D (or C) property into another Grain bag.
fn with_fresh_property(base: &EffectNode, fresh: &EffectNode, parameter: &str) -> EffectNode {
    let mut value = serde_json::to_value(base).expect("serialize base");
    let fresh_value = serde_json::to_value(fresh).expect("serialize fresh");
    value["properties"]["properties"].as_object_mut().expect("property map").insert(
        path(parameter),
        fresh_value["properties"]["properties"][path(parameter)].clone(),
    );
    serde_json::from_value(value).expect("deserialize inserted property")
}

#[derive(Default)]
struct RecordingHasher {
    bytes: Vec<u8>,
}

impl Hasher for RecordingHasher {
    fn finish(&self) -> u64 {
        0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }
}

fn op_hash_bytes(op: &EffectRenderOp) -> Vec<u8> {
    let mut hasher = RecordingHasher::default();
    op.hash_signature(&mut hasher);
    hasher.bytes
}

fn hash_tag(op: &EffectRenderOp) -> u8 {
    *op_hash_bytes(op).first().expect("hash tag byte")
}

fn shape_tag(op: &EffectRenderOp) -> u8 {
    crate::heterogeneous_execution::effect_operation_shape_tag(op)
}

fn signature(effect: &EffectNode) -> u64 {
    plain_compiled(effect, tt(0)).signature_hash()
}

fn invalid(error: &EffectGraphBuildError, needle: &str) {
    match error {
        EffectGraphBuildError::InvalidAuthorState { reason, .. } => assert!(
            reason.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()),
            "reason {reason:?} should mention {needle:?}"
        ),
        other => panic!("expected InvalidAuthorState mentioning {needle:?}, got {other:?}"),
    }
}

fn schema(effect: &EffectNode) -> Result<(), EffectGraphBuildError> {
    let definition = effect_definition(&EffectType::Grain).expect("definition");
    crate::prepared::validate_effect_schema_in_project(effect, &definition, None)
}

fn float_view_with_sampling(
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
    sampling: ImageSampling,
) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(width, height),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        sampling,
        pixels,
    )
}

fn plain_compiled(effect: &EffectNode, time: TimelineTime) -> Arc<CompiledEffectGraph> {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, WS)
        .expect("compile Film Grain graph")
}

fn run_compiled_with_sampling(
    compiled: &CompiledEffectGraph,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
    sampling: ImageSampling,
) -> Vec<[f32; 4]> {
    assert!(compiled_effect_graph_supports_rgba_f32(compiled));
    apply_compiled_effect_graph_rgba_f32(
        float_view_with_sampling(pixels, width, height, sampling),
        compiled,
        0,
    )
    .expect("execute Film Grain graph")
    .pixels()
    .to_vec()
}

fn run_plain(
    effect: &EffectNode,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
    time: TimelineTime,
) -> Vec<[f32; 4]> {
    let compiled = plain_compiled(effect, time);
    run_compiled_with_sampling(&compiled, pixels, width, height, ImageSampling::UNIT_SQUARE)
}

fn run_preview_with_sampling(
    effect: &EffectNode,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
    sampling: ImageSampling,
) -> Vec<[f32; 4]> {
    let compiled = plain_compiled(effect, tt(0));
    run_compiled_with_sampling(&compiled, pixels, width, height, sampling)
}

fn build(effect: &EffectNode) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    build_effect_render_graph(std::slice::from_ref(effect), tt(0), WS)
}

fn film_grain_graphs(effect: &EffectNode) -> Vec<FilmGrainGrade> {
    build(effect)
        .expect("build Film Grain graph")
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::FilmGrain { grade }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::FilmGrain { grade }, ..
            } => Some(*grade),
            _ => None,
        })
        .collect()
}

fn film_grain_op(effect: &EffectNode) -> Option<FilmGrainGrade> {
    film_grain_graphs(effect).into_iter().next()
}

fn node_grade(effect: &EffectNode) -> FilmGrainGrade {
    film_grain_op(effect).expect("Film Grain op")
}

fn film_grain_op_count(effect: &EffectNode) -> usize {
    film_grain_graphs(effect).len()
}

fn legacy_op(effect: &EffectNode) -> Option<f32> {
    build(effect).expect("build legacy Grain graph").nodes.iter().find_map(|node| {
        match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Grain { amount }, .. }
            | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Grain { amount }, .. } => {
                Some(*amount)
            }
            _ => None,
        }
    })
}

fn preview_window_nodes(graph: &EffectRenderGraph) -> Vec<EffectPreviewWindow> {
    graph
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::PreviewWindow { window, .. } => Some(*window),
            _ => None,
        })
        .collect()
}

fn default_parameters() -> FilmGrainParameters {
    FilmGrainParameters::default()
}

fn frame_context() -> EffectFrameContext {
    EffectFrameContext::new(
        Rational::FPS_25,
        EffectProjectGeometry::new(64, 64, SampleAspectRatio::SQUARE).expect("geometry"),
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(2, 1).expect("2s"))
            .expect("range"),
    )
    .expect("frame context")
}

fn prepare(
    effect: &EffectNode,
    frame_context: Option<EffectFrameContext>,
) -> PreparedEffectProgram {
    match frame_context {
        Some(context) => PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            std::slice::from_ref(effect),
            &[],
            &[],
            &[],
            WS,
            context,
            &LutPreparationCache::uncached(),
        )
        .expect("prepare Film Grain with frame context"),
        None => PreparedEffectProgram::prepare(std::slice::from_ref(effect), &[], WS)
            .expect("prepare Film Grain program"),
    }
}

fn source(asset: AssetId, offset: TimelineTime) -> VisualSourceReference {
    VisualSourceReference::Asset {
        asset_id: asset,
        retime: VisualSourceRetime { time_offset: offset, ..Default::default() },
    }
}

fn test_frame(width: usize, height: usize) -> Vec<[f32; 4]> {
    let mut frame = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let u = x as f32 / (width - 1).max(1) as f32;
            let v = y as f32 / (height - 1).max(1) as f32;
            let alpha = match (x + 2 * y) % 9 {
                0 => 0.0,
                1 => 0.25,
                4 => 0.5,
                _ => 1.0,
            };
            frame.push([
                -0.2 + 1.8 * u + 0.15 * v,
                0.05 + 1.1 * v - 0.1 * u,
                0.15 + 0.6 * (u * v) + 0.25 * (1.0 - v),
                alpha,
            ]);
        }
    }
    frame
}

fn assert_pixels_bits(actual: &[[f32; 4]], expected: &[[f32; 4]]) {
    assert_eq!(actual.len(), expected.len());
    for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
        for channel in 0..4 {
            assert_eq!(
                actual[channel].to_bits(),
                expected[channel].to_bits(),
                "pixel {index} channel {channel}: actual {actual:?} expected {expected:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Clean-room preset kernel oracle (only the documented default parameter row)
// ---------------------------------------------------------------------------

fn oracle_tone_weight(midpoint: f32, luma: f32) -> f32 {
    let shadows_basis = if midpoint > 0.0 {
        (1.0 - luma / midpoint).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let highlights_basis = if midpoint < 1.0 {
        ((luma - midpoint) / (1.0 - midpoint)).clamp(0.0, 1.0)
    } else if luma >= 1.0 {
        1.0
    } else {
        0.0
    };
    let midtones_basis = (1.0 - shadows_basis - highlights_basis).max(0.0);
    let shadows = 1.0_f32;
    let midtones = 1.0_f32;
    let highlights = 1.0_f32;
    shadows * shadows_basis + midtones * midtones_basis + highlights * highlights_basis
}

fn oracle_lattice_phase(t: f32, softness: f32) -> f32 {
    let s = softness / 10.0;
    let quintic = t * t * t * (t * (6.0 * t - 15.0) + 10.0);
    (1.0 - s) * t + s * quintic
}

#[allow(clippy::too_many_arguments)]
fn oracle_field(
    seed: u32,
    sample_index: i64,
    base_salt: u32,
    pattern_salt: u32,
    scale_x: f32,
    scale_y: f32,
    softness: f32,
    x: f32,
    y: f32,
) -> f32 {
    let salt = noise_hash(
        seed,
        sample_index as u32,
        base_salt.wrapping_add(pattern_salt),
    );
    let qx = x / scale_x;
    let qy = y / scale_y;
    let ix_floor = qx.floor();
    let iy_floor = qy.floor();
    let fx = oracle_lattice_phase(qx - ix_floor, softness);
    let fy = oracle_lattice_phase(qy - iy_floor, softness);
    let ix = (ix_floor as i64) as u32;
    let iy = (iy_floor as i64) as u32;
    let ix_next = ix.wrapping_add(1);
    let iy_next = iy.wrapping_add(1);
    let v00 = noise_sample(ix, iy, salt);
    let v10 = noise_sample(ix_next, iy, salt);
    let v01 = noise_sample(ix, iy_next, salt);
    let v11 = noise_sample(ix_next, iy_next, salt);
    let top = v00 + (v10 - v00) * fx;
    let bottom = v01 + (v11 - v01) * fx;
    top + (bottom - top) * fy
}

/// Independent oracle for `FilmGrainParameters::default()` at frame coordinate
/// zero on a chosen preset: the Stage-A/B formula with the preset profile
/// multiplied in exactly as the design states.
fn oracle_default_preset_frame(
    preset: FilmGrainPreset,
    monochrome: bool,
    pixels: &[[f32; 4]],
    width: usize,
    height: usize,
) -> Vec<[f32; 4]> {
    assert_eq!(pixels.len(), width * height);
    let p = FilmGrainParameters { monochrome, ..FilmGrainParameters::default() };
    let profile = preset.profile();
    let base = (1.0 + p.grain_size) * profile.size_gain;
    let aspect = 0.25 + 0.75 * p.aspect_ratio;
    let scale_x = base * aspect;
    let scale_y = base / aspect;
    let mut out = Vec::with_capacity(pixels.len());
    for (index, pixel) in pixels.iter().enumerate() {
        if !pixel.iter().all(|component| component.is_finite()) || pixel[3] <= 0.0 {
            out.push(*pixel);
            continue;
        }
        let x = (index % width) as f32 + 0.5;
        let y = (index / width) as f32 + 0.5;
        let fields = if monochrome {
            let n = oracle_field(
                0,
                0,
                NOISE_SALT_LUMINANCE,
                profile.pattern_salt,
                scale_x,
                scale_y,
                p.softness,
                x,
                y,
            );
            [n, n, n]
        } else {
            [
                oracle_field(
                    0,
                    0,
                    NOISE_SALT_RED,
                    profile.pattern_salt,
                    scale_x,
                    scale_y,
                    p.softness,
                    x,
                    y,
                ),
                oracle_field(
                    0,
                    0,
                    NOISE_SALT_GREEN,
                    profile.pattern_salt,
                    scale_x,
                    scale_y,
                    p.softness,
                    x,
                    y,
                ),
                oracle_field(
                    0,
                    0,
                    NOISE_SALT_BLUE,
                    profile.pattern_salt,
                    scale_x,
                    scale_y,
                    p.softness,
                    x,
                    y,
                ),
            ]
        };
        let source_luma =
            (0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2]).clamp(0.0, 1.0);
        let weight = oracle_tone_weight(p.midpoint, source_luma);
        let mut output = [0.0_f32; 3];
        for channel in 0..3 {
            // Monochrome uses the shared luma field and ignores strength_gain;
            // coloured presets multiply the authored (default 1) strength by
            // the per-channel stock gain.
            let gain = if monochrome {
                1.0
            } else {
                profile.strength_gain[channel]
            };
            let delta = 0.04_f32 * profile.intensity_gain * gain * weight * fields[channel];
            let source = pixel[channel];
            let s = source.clamp(0.0, 1.0);
            output[channel] = source + (1.0 - s) * (1.0 - s) * delta;
        }
        out.push([output[0], output[1], output[2], pixel[3]]);
    }
    out
}

fn oracle_rectangle_coverage(bounds: [f32; 4], x: f32, y: f32) -> f32 {
    let [left, top, right, bottom] = bounds;
    ((x + 1.0).min(right) - x.max(left)).clamp(0.0, 1.0)
        * ((y + 1.0).min(bottom) - y.max(top)).clamp(0.0, 1.0)
}

/// Independent oracle for `EffectPreviewWindow`'s source-pixel rectangle:
/// area-weighted original/processed mix, then the inward one-pixel border
/// coverage difference times border alpha; alpha is never written.
fn oracle_preview_rows(
    original: &[[f32; 4]],
    processed: &[[f32; 4]],
    width: u32,
    height: u32,
    window: EffectPreviewWindow,
    sampling: ImageSampling,
) -> Vec<[f32; 4]> {
    assert_eq!(original.len(), processed.len());
    assert_eq!(original.len(), (width as usize) * (height as usize));
    let [outer, inner, border] = window.gpu_controls(sampling);
    let mut out = original.to_vec();
    for row in 0..height {
        for column in 0..width {
            let index = (row * width + column) as usize;
            let x = column as f32;
            let y = row as f32;
            let weight = oracle_rectangle_coverage(outer, x, y);
            if weight == 0.0 {
                continue;
            }
            let border_weight = (weight - oracle_rectangle_coverage(inner, x, y)) * border[3];
            for channel in 0..3 {
                let picture = if weight == 1.0 {
                    processed[index][channel]
                } else {
                    original[index][channel] * (1.0 - weight) + processed[index][channel] * weight
                };
                out[index][channel] = if border_weight == 0.0 {
                    picture
                } else {
                    picture * (1.0 - border_weight) + border[channel] * border_weight
                };
            }
        }
    }
    out
}

/// An in-range non-identity test frame for the larger preview windows: RGB
/// stays inside `[0, 1]` so the default Film blend mode has an effect, while
/// the alpha pattern still includes zero, fractional and opaque pixels.
fn grid_pixels(width: u32, height: u32) -> Vec<[f32; 4]> {
    (0..width * height)
        .map(|index| {
            let x = (index % width) as f32;
            let y = (index / width) as f32;
            let u = x / width.saturating_sub(1).max(1) as f32;
            let v = y / height.saturating_sub(1).max(1) as f32;
            let alpha = match index % 11 {
                0 => 0.0,
                3 => 0.25,
                7 => 0.5,
                _ => 1.0,
            };
            [
                0.07 + 0.60 * u + 0.10 * v,
                0.13 + 0.55 * v + 0.10 * u,
                0.21 + 0.40 * (u * v) + 0.25 * (1.0 - v),
                alpha,
            ]
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

#[test]
fn stage_d_schema_is_the_fresh_51_row_contract_in_exact_order() {
    let fresh = EffectNode::with_defaults(EffectType::Grain);
    assert_eq!(fresh.properties.iter().count(), 51);
    assert!(grain_uses_film_grain_dialect(&fresh));
    assert_eq!(film_grain_dialect(&fresh), Ok(FilmGrainDialect::StageD));

    // Display order: legacy amount/size first, then the 31 Stage-A/B, then the
    // 11 Stage C rows, then the seven Stage D rows in schema order.
    let mut ordered = fresh.properties.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|(_, property)| {
        property.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX)
    });
    let keys_in_order = ordered
        .iter()
        .map(|(_, property)| {
            property
                .descriptor
                .schema
                .parameter_id
                .as_str()
                .rsplit('.')
                .next()
                .unwrap()
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(keys_in_order.len(), 51);
    assert_eq!(
        keys_in_order[44..].iter().map(String::as_str).collect::<Vec<_>>(),
        FILM_GRAIN_STAGE_D_PARAMETER_IDS
    );
    assert_eq!(
        keys_in_order[33..44].iter().map(String::as_str).collect::<Vec<_>>(),
        FILM_GRAIN_STAGE_C_PARAMETER_IDS,
        "Stage C stays the preserved 44-property shape before Stage D"
    );

    let row = |parameter: &str| {
        fresh
            .properties
            .property(&path(parameter))
            .unwrap_or_else(|| panic!("fresh Stage D property {parameter}"))
            .descriptor
            .schema
            .clone()
    };
    let display_group = |parameter: &str| {
        fresh
            .properties
            .property(&path(parameter))
            .unwrap_or_else(|| panic!("fresh Stage D property {parameter}"))
            .descriptor
            .ui_metadata
            .group_name
            .clone()
    };

    // All seven Stage D rows use the builtin label address shape. `preset`
    // reuses the existing 颗粒 group; the six viewer rows use the new
    // 颗粒预览区域 group.
    for parameter in FILM_GRAIN_STAGE_D_PARAMETER_IDS {
        let schema = row(parameter);
        assert_eq!(
            schema.parameter_id.as_str(),
            format!("mondrian.effect.builtin.grain.{parameter}")
        );
        assert_eq!(
            schema.message_id,
            format!("mondrian.effect.builtin.grain.{parameter}.label")
        );
        assert_eq!(
            display_group(parameter).as_deref(),
            Some(if parameter == "preset" {
                "颗粒"
            } else {
                "颗粒预览区域"
            }),
            "{parameter} group"
        );
    }

    // `preset`: a 14-option non-animatable menu in Mondrian display order,
    // default `none`, under 颗粒; semantic keys and stock-header captions.
    let preset = row("preset");
    assert_eq!(preset.value_type, PropertyValueType::Enum);
    assert_eq!(preset.default_value, menu("none"));
    assert!(!preset.is_animatable);
    assert!(preset.numeric.is_none());
    assert_eq!(preset.unit, ParameterUnit::Unitless);
    let expected_preset_keys = [
        "none",
        "eastman_exr_50d_5245",
        "eastman_color_neg_ii_100t_5247",
        "eastman_exr_100t_5248",
        "eastman_color_neg_100t_5254",
        "kodak_vision_200t_5274",
        "kodak_vision_250d_5246",
        "kodak_vision_320t_5277",
        "eastman_color_high_speed_neg_400t_5294",
        "kodak_vision_500t_5279",
        "kodak_expression_500t_5284",
        "eastman_exr_500t_5296",
        "kodak_vision_800t_5289",
        "kodak_sfx_200t",
    ];
    assert_eq!(
        preset.enum_options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
        expected_preset_keys,
        "none + thirteen selectable stock keys; no separator or custom 15th option"
    );
    assert_eq!(preset.enum_options.len(), 14);
    assert!(preset.enum_options.iter().all(|option| !option.key.is_empty()));
    for option in &preset.enum_options {
        assert_eq!(
            option.message_id,
            format!("builtin.grain.preset.{}", option.key),
            "preset option message id"
        );
    }
    assert_eq!(
        preset
            .enum_options
            .iter()
            .map(|option| option.display_name.as_str())
            .collect::<Vec<_>>(),
        [
            "无",
            "Eastman EXR 50D (5245)",
            "Eastman Color Neg II 100T (5247)",
            "Eastman EXR 100T (5248)",
            "Eastman Color Neg 100T (5254)",
            "Kodak Vision 200T (5274)",
            "Kodak Vision 250D (5246)",
            "Kodak Vision 320T (5277)",
            "Eastman Color High Speed Neg 400T (5294)",
            "Kodak Vision 500T (5279)",
            "Kodak Expression 500T (5284)",
            "Eastman EXR 500T (5296)",
            "Kodak Vision 800T (5289)",
            "Kodak SFX 200T",
        ],
        "stock labels exactly match the shipped .grain header titles"
    );

    // `view`: final default / preview, non-animatable, in the preview group.
    let view = row("view");
    assert_eq!(view.value_type, PropertyValueType::Enum);
    assert_eq!(view.default_value, menu("final"));
    assert!(!view.is_animatable);
    assert!(view.numeric.is_none());
    assert_eq!(view.unit, ParameterUnit::Unitless);
    assert_eq!(
        view.enum_options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
        ["final", "preview"],
        "no matte/samples options in this stage"
    );
    assert_eq!(
        view.enum_options
            .iter()
            .map(|option| option.display_name.as_str())
            .collect::<Vec<_>>(),
        ["最终输出", "预览"]
    );
    for option in &view.enum_options {
        assert_eq!(
            option.message_id,
            format!("builtin.grain.view.{}", option.key)
        );
    }

    // preview_center: Vec2 default [128,128], source pixels, no hard range.
    let center = row("preview_center");
    assert_eq!(center.value_type, PropertyValueType::Vec2);
    assert_eq!(center.default_value, vec2(128.0, 128.0));
    assert_eq!(center.unit, ParameterUnit::Pixels);
    assert!(center.is_animatable);

    // preview_width/height: Float 200 default, inclusive 50..=1024, step 1.
    for (parameter, default) in [
        ("preview_width", FILM_GRAIN_DEFAULT_PREVIEW_WIDTH),
        ("preview_height", FILM_GRAIN_DEFAULT_PREVIEW_HEIGHT),
    ] {
        let schema = row(parameter);
        assert_eq!(schema.value_type, PropertyValueType::Float, "{parameter}");
        assert_eq!(schema.default_value, float(default), "{parameter} default");
        assert_eq!(schema.unit, ParameterUnit::Pixels, "{parameter} unit");
        assert!(schema.is_animatable, "{parameter} animatable");
        let numeric = schema.numeric.as_ref().unwrap_or_else(|| panic!("{parameter} numeric"));
        assert_eq!(numeric.len(), 1);
        assert_eq!(
            numeric[0].hard_range.min,
            f64::from(FILM_GRAIN_MIN_PREVIEW_SIZE)
        );
        assert_eq!(
            numeric[0].hard_range.max,
            f64::from(FILM_GRAIN_MAX_PREVIEW_SIZE)
        );
        assert_eq!(numeric[0].step, Some(1.0), "{parameter} step");
    }

    // preview_border: Bool default true.
    let border = row("preview_border");
    assert_eq!(border.value_type, PropertyValueType::Bool);
    assert_eq!(border.default_value, boolean(true));
    assert!(border.numeric.is_none());
    assert_eq!(border.unit, ParameterUnit::Unitless);
    assert!(border.is_animatable);

    // preview_border_color: RGBA Color default opaque white, all four
    // components hard-bounded 0..=1 (alpha 0 disables the border).
    let border_color = row("preview_border_color");
    assert_eq!(border_color.value_type, PropertyValueType::Color);
    assert_eq!(
        border_color.default_value,
        rgba(1.0, 1.0, 1.0, 1.0),
        "default box colour is opaque white"
    );
    let numeric = border_color.numeric.as_ref().expect("border color numeric contract");
    assert_eq!(numeric.len(), 4, "RGBA channels incl. alpha");
    for contract in numeric {
        assert_eq!(contract.hard_range.min, 0.0);
        assert_eq!(contract.hard_range.max, 1.0);
    }
    assert_eq!(border_color.unit, ParameterUnit::Unitless);
    assert!(border_color.is_animatable);

    // Constants and defaults agree with the parsed fresh Stage D controls.
    assert_eq!(FilmGrainPreset::DEFAULT, FilmGrainPreset::None);
    assert_eq!(FilmGrainPreset::ALL.len(), 14);
    assert_eq!(FilmGrainView::DEFAULT, FilmGrainView::Final);
    assert_eq!(
        FilmGrainView::ALL,
        [FilmGrainView::Final, FilmGrainView::Preview]
    );
    assert_eq!(FILM_GRAIN_DEFAULT_PRESET, FilmGrainPreset::None);
    assert_eq!(FILM_GRAIN_DEFAULT_VIEW, FilmGrainView::Final);
    assert_eq!(FILM_GRAIN_DEFAULT_PREVIEW_CENTER, [128.0, 128.0]);
    assert_eq!(FILM_GRAIN_DEFAULT_PREVIEW_WIDTH, 200.0);
    assert_eq!(FILM_GRAIN_DEFAULT_PREVIEW_HEIGHT, 200.0);
    assert_eq!(
        FILM_GRAIN_DEFAULT_PREVIEW_BORDER_COLOR,
        [1.0, 1.0, 1.0, 1.0]
    );
    assert_eq!(FILM_GRAIN_MIN_PREVIEW_SIZE, 50.0);
    assert_eq!(FILM_GRAIN_MAX_PREVIEW_SIZE, 1024.0);
    let fresh = fresh_node(&[]);
    assert_eq!(
        film_grain_stage_d_from_node(&fresh, tt(0)),
        Ok(Some(FilmGrainStageD {
            preset: FilmGrainPreset::None,
            view: FilmGrainView::Final,
            center: [128.0, 128.0],
            width: 200.0,
            height: 200.0,
            border: [1.0, 1.0, 1.0, 1.0],
        }))
    );
    assert_eq!(
        film_grain_grade_from_node(&fresh, tt(0), None).unwrap().unwrap().preset(),
        FilmGrainPreset::None
    );

    // No placeholder synonyms, no extra option, no new category/effect key.
    for absent in [
        "center",
        "width",
        "height",
        "center_x",
        "center_y",
        "custom_preset",
        "show_box",
        "box_color",
        "blend_view",
        "viewing_mode",
    ] {
        assert!(
            fresh.properties.property(&path(absent)).is_none(),
            "Stage D must not add placeholder/synonym key {absent}"
        );
    }
    assert_eq!(
        effect_library_types()
            .into_iter()
            .filter(|effect_type| effect_type.key().starts_with("builtin."))
            .count(),
        crate::EXPECTED_BUILTIN_COUNT,
        "check the complete effect catalog"
    );
}

// ---------------------------------------------------------------------------
// Compatibility: fresh 51, Stage C 44, Stage A/B 33, legacy subsets
// ---------------------------------------------------------------------------

fn legacy_grain_noise(x: u32, y: u32, frame_seed: i64) -> f32 {
    let mut value = x
        .wrapping_mul(1973)
        .wrapping_add(y.wrapping_mul(9277))
        .wrapping_add((frame_seed as u32).wrapping_mul(26699))
        .wrapping_add(0x68bc_21eb);
    value ^= value << 13;
    value ^= value >> 17;
    value ^= value << 5;
    (value as f32 / u32::MAX as f32) * 2.0 - 1.0
}

#[test]
fn stage_d_default_equals_stage_c_and_preserves_33_44_and_legacy_shapes() {
    let width = 19u32;
    let height = 13u32;
    let pixels = test_frame(width as usize, height as usize);
    let fresh = fresh_node(&[]);
    let stage_c = stage_c_node(&[]);
    let stage_ab = stage_ab_node(&[]);
    let legacy = legacy_node(&[("amount", float(0.25))]);

    assert_eq!(stage_c.properties.iter().count(), 44);
    assert_eq!(stage_ab.properties.iter().count(), 33);
    assert!(grain_uses_film_grain_dialect(&fresh));
    assert!(grain_uses_film_grain_dialect(&stage_c));
    assert!(grain_uses_film_grain_dialect(&stage_ab));
    assert!(!grain_uses_film_grain_dialect(&legacy));
    assert_eq!(film_grain_dialect(&fresh), Ok(FilmGrainDialect::StageD));
    assert_eq!(film_grain_dialect(&stage_c), Ok(FilmGrainDialect::StageC));
    assert_eq!(film_grain_dialect(&stage_ab), Ok(FilmGrainDialect::StageAb));
    assert_eq!(film_grain_dialect(&legacy), Ok(FilmGrainDialect::Legacy));

    // Stage-D default is the exact Stage-C default and the preserved Stage-A/B
    // default: same grade, matte snapshot, graph identity and pixels.
    assert_eq!(
        film_grain_stage_d_from_node(&fresh, tt(0)),
        Ok(Some(FilmGrainStageD::default()))
    );
    assert_eq!(film_grain_stage_d_from_node(&stage_c, tt(0)), Ok(None));
    assert_eq!(film_grain_stage_d_from_node(&stage_ab, tt(0)), Ok(None));
    assert_eq!(film_grain_stage_d_from_node(&legacy, tt(0)), Ok(None));
    assert_eq!(
        film_grain_stage_c_from_node(&fresh, tt(0)),
        Ok(Some(FilmGrainStageC::default())),
        "Stage D still exposes the Stage C matte snapshot"
    );
    assert_eq!(
        film_grain_stage_c_from_node(&stage_c, tt(0)),
        Ok(Some(FilmGrainStageC::default()))
    );
    assert_eq!(film_grain_stage_c_from_node(&stage_ab, tt(0)), Ok(None));
    assert_eq!(film_grain_stage_c_from_node(&legacy, tt(0)), Ok(None));

    assert_eq!(node_grade(&fresh), FilmGrainGrade::default());
    assert_eq!(node_grade(&stage_c), FilmGrainGrade::default());
    assert_eq!(node_grade(&stage_ab), FilmGrainGrade::default());
    assert_eq!(node_grade(&fresh).preset(), FilmGrainPreset::None);
    assert_eq!(
        film_grain_stage_d_from_node(&fresh, tt(0)).unwrap().unwrap().preset,
        FilmGrainPreset::None
    );

    let fresh_graph = plain_compiled(&fresh, tt(0));
    let stage_c_graph = plain_compiled(&stage_c, tt(0));
    let stage_ab_graph = plain_compiled(&stage_ab, tt(0));
    assert_eq!(fresh_graph.graph().nodes.len(), 2);
    assert_eq!(stage_c_graph.graph().nodes.len(), 2);
    assert_eq!(stage_ab_graph.graph().nodes.len(), 2);
    assert_eq!(fresh_graph.signature_hash(), stage_c_graph.signature_hash());
    assert_eq!(
        fresh_graph.signature_hash(),
        stage_ab_graph.signature_hash()
    );
    assert!(preview_window_nodes(fresh_graph.graph()).is_empty());
    assert!(!fresh_graph.uses_source_grid_observation());
    let fresh_pixels = run_plain(&fresh, &pixels, width, height, tt(0));
    let stage_c_pixels = run_plain(&stage_c, &pixels, width, height, tt(0));
    let stage_ab_pixels = run_plain(&stage_ab, &pixels, width, height, tt(0));
    assert_eq!(fresh_pixels, stage_c_pixels);
    assert_eq!(fresh_pixels, stage_ab_pixels);
    assert_ne!(fresh_pixels, pixels, "fresh default is non-identity");

    // All four structural shapes pass the prepared project schema gate.
    for legal in [&fresh, &stage_c, &stage_ab, &legacy] {
        schema(legal).expect("Grain shape validates against the bound definition");
    }

    // Non-default Stage C and Stage A/B bags remain equivalent to a Stage-D bag
    // carrying the same authored values and the inert Stage-D defaults.
    let stage_c_params: &[(&str, PropertyValue)] = &[
        ("intensity", float(2.0)),
        ("grain_size", float(2.5)),
        ("blend_amount", float(50.0)),
        ("match_mode", menu("red")),
        ("blend_mode", menu("screen")),
    ];
    let stage_c_changed = stage_c_node(stage_c_params);
    let stage_d_changed = fresh_node(stage_c_params);
    let stage_c_sig = signature(&stage_c_changed);
    let stage_d_sig = signature(&stage_d_changed);
    assert_eq!(
        stage_c_sig, stage_d_sig,
        "Stage-D defaults add no graph node or hash"
    );
    assert_eq!(node_grade(&stage_c_changed), node_grade(&stage_d_changed));
    assert_eq!(
        run_plain(&stage_c_changed, &pixels, width, height, tt(0)),
        run_plain(&stage_d_changed, &pixels, width, height, tt(0))
    );
    let stage_ab_params: &[(&str, PropertyValue)] =
        &[("intensity", float(2.0)), ("tint_amount", float(40.0))];
    let stage_ab_changed = stage_ab_node(stage_ab_params);
    let stage_d_ab = fresh_node(stage_ab_params);
    assert_eq!(signature(&stage_ab_changed), signature(&stage_d_ab));
    assert_eq!(
        run_plain(&stage_ab_changed, &pixels, width, height, tt(0)),
        run_plain(&stage_d_ab, &pixels, width, height, tt(0))
    );
    // Stage-C-only bags with a partial later-stage value would fail closed;
    // here a non-default Stage-C matte with the default Stage-D values reaches
    // the same pixels as the explicit Stage-D equivalent.
    assert_eq!(
        film_grain_dialect(&stage_c_changed),
        Ok(FilmGrainDialect::StageC)
    );
    assert_eq!(
        film_grain_dialect(&stage_d_changed),
        Ok(FilmGrainDialect::StageD)
    );

    // 51-row serialization reopens as the intact Stage-D bag; every descriptor
    // (legacy, A/B, C, D) is stored.
    let serialized = serde_json::to_value(&fresh).expect("serialize fresh Stage D");
    let bag = serialized["properties"]["properties"].as_object().expect("property map");
    assert_eq!(bag.len(), 51);
    for parameter in FILM_GRAIN_LEGACY_PARAMETER_IDS
        .into_iter()
        .chain(FILM_GRAIN_V2_PARAMETER_IDS)
        .chain(FILM_GRAIN_STAGE_C_PARAMETER_IDS)
        .chain(FILM_GRAIN_STAGE_D_PARAMETER_IDS)
    {
        assert!(
            bag.contains_key(&path(parameter)),
            "fresh JSON missing {parameter}"
        );
    }
    let reopened: EffectNode =
        serde_json::from_value(serialized).expect("deserialize fresh Stage D node");
    assert_eq!(reopened.properties.iter().count(), 51);
    assert_eq!(film_grain_dialect(&reopened), Ok(FilmGrainDialect::StageD));
    assert_eq!(node_grade(&reopened), FilmGrainGrade::default());
    assert_eq!(signature(&reopened), signature(&fresh));
    assert_eq!(
        run_plain(&reopened, &pixels, width, height, tt(0)),
        fresh_pixels
    );
    schema(&reopened).expect("reopened Stage-D bag validates");

    // Frozen legacy subsets keep the old amount-only op (hash 5 / shape 6),
    // its independent pixel oracle and the absence of any FilmGrain op.
    let amount_only = legacy_node(&[("amount", float(0.25))]);
    let legacy_graph = build(&amount_only).expect("legacy amount compiles");
    assert_eq!(legacy_op(&amount_only), Some(0.25));
    assert_eq!(film_grain_op_count(&amount_only), 0);
    assert_eq!(film_grain_stage_d_from_node(&amount_only, tt(0)), Ok(None));
    assert_eq!(hash_tag(&EffectRenderOp::Grain { amount: 0.25 }), 5);
    assert_eq!(shape_tag(&EffectRenderOp::Grain { amount: 0.25 }), 6);
    assert_eq!(legacy_graph.nodes.len(), 2);
    let legacy_pixels = run_plain(&amount_only, &pixels, width, height, tt(0));
    let mut expected_legacy = pixels.clone();
    for (index, pixel) in expected_legacy.iter_mut().enumerate() {
        if pixel[3].clamp(0.0, 1.0) <= 0.0 {
            continue;
        }
        let noise = legacy_grain_noise(index as u32 % width, index as u32 / width, 0) * 0.25 * 0.18;
        pixel[0] += noise;
        pixel[1] += noise;
        pixel[2] += noise;
    }
    assert_pixels_bits(&legacy_pixels, &expected_legacy);
    // A legacy bag carrying only `size` (or nothing) still emits no op.
    let mut size_only = EffectNode::with_defaults(EffectType::Grain);
    size_only.properties = crate::effect::legacy_grain_properties();
    size_only = remove(&size_only, "amount");
    assert_eq!(film_grain_dialect(&size_only), Ok(FilmGrainDialect::Legacy));
    assert_eq!(legacy_op(&size_only), None);
    schema(&size_only).expect("legacy size-only subset still validates");
}

#[test]
fn stage_d_dialect_requires_all_51_and_fails_closed_for_partial_and_mixed_bags() {
    let fresh = fresh_node(&[]);

    // Every Stage-D key is mandatory in a Stage-D bag; removing any one names
    // that parameter and stays v2 for the Inspector.
    for parameter in FILM_GRAIN_STAGE_D_PARAMETER_IDS {
        let partial = remove(&fresh, parameter);
        assert!(
            grain_uses_film_grain_dialect(&partial),
            "missing Stage D {parameter} stays v2 for the Inspector"
        );
        assert_eq!(
            film_grain_dialect(&partial),
            Err(FilmGrainError::MissingParameter { parameter }),
            "missing Stage D {parameter}"
        );
        let error = build(&partial).expect_err("partial Stage-D bag must fail closed");
        invalid(&error, "film grain");
        invalid(&error, parameter);
        assert_eq!(
            film_grain_stage_d_from_node(&partial, tt(0)),
            Err(FilmGrainError::MissingParameter { parameter })
        );
    }
    // Missing Stage C keys on a Stage-D bag are still caught by the Stage-D
    // complete-bag rule and name the first missing parameter.
    for parameter in ["blend_amount", "matte_size"] {
        let partial = remove(&fresh, parameter);
        assert_eq!(
            film_grain_dialect(&partial),
            Err(FilmGrainError::MissingParameter { parameter })
        );
        let error = build(&partial).expect_err("Stage-D bag missing Stage C key must fail");
        invalid(&error, parameter);
    }
    // The inert legacy rows are stored and mandatory in every v2 shape.
    for parameter in FILM_GRAIN_LEGACY_PARAMETER_IDS {
        let partial = remove(&fresh, parameter);
        assert_eq!(
            film_grain_dialect(&partial),
            Err(FilmGrainError::MissingParameter { parameter })
        );
        let error = build(&partial).expect_err("Stage-D bag missing a legacy row must fail");
        invalid(&error, parameter);
    }

    // 33-property Stage-A/B bag plus only the `preset` Stage-D key: any Stage-D
    // key selects Stage-D and requires all 51, so the first missing Stage C
    // descriptor is named.
    let stage_ab = stage_ab_node(&[]);
    let ab_with_preset = with_fresh_property(&stage_ab, &fresh, "preset");
    assert!(grain_uses_film_grain_dialect(&ab_with_preset));
    assert_eq!(
        film_grain_dialect(&ab_with_preset),
        Err(FilmGrainError::MissingParameter { parameter: "blend_amount" })
    );
    invalid(
        &build(&ab_with_preset).expect_err("33 + Stage D key must fail"),
        "blend_amount",
    );

    // Preserved 44-property Stage-C bag plus only `preset`: any Stage-D key
    // requires the seven Stage-D descriptors, so the first missing one (`view`)
    // is named instead of silently accepting 44 + 1.
    let stage_c = stage_c_node(&[]);
    let c_with_preset = with_fresh_property(&stage_c, &fresh, "preset");
    assert!(grain_uses_film_grain_dialect(&c_with_preset));
    assert_eq!(
        film_grain_dialect(&c_with_preset),
        Err(FilmGrainError::MissingParameter { parameter: "view" })
    );
    invalid(
        &build(&c_with_preset).expect_err("44 + Stage D key must fail"),
        "view",
    );

    // A legacy bag plus any Stage-D key stays structurally v2 and then fails as
    // an incomplete v2 bag; it is never silently kept as legacy.
    let legacy = legacy_node(&[("amount", float(0.25))]);
    for parameter in FILM_GRAIN_STAGE_D_PARAMETER_IDS {
        let legacy_with_key = with_fresh_property(&legacy, &fresh, parameter);
        assert!(
            grain_uses_film_grain_dialect(&legacy_with_key),
            "legacy + Stage D {parameter} must stay structurally v2"
        );
        assert_eq!(
            film_grain_dialect(&legacy_with_key),
            Err(FilmGrainError::MissingParameter { parameter: "intensity" }),
            "legacy + Stage D {parameter}"
        );
    }
    let legacy_with_preset = with_fresh_property(&legacy, &fresh, "preset");
    invalid(
        &build(&legacy_with_preset).expect_err("legacy + Stage D key must fail"),
        "intensity",
    );

    // A bag carrying all 51 descriptors plus a non-canonical duplicate key is
    // MixedDialect; the 51 wording replaces the old 44-only message.
    let extra = with_extra_key(&fresh);
    assert_eq!(
        film_grain_dialect(&extra),
        Err(FilmGrainError::MixedDialect)
    );
    let error = build(&extra).expect_err("Stage-D extra key must fail");
    invalid(&error, "legacy amount/size subset");
    invalid(&error, "fresh 51-property v2 bag");

    // A bag with all seven Stage-D descriptors and only a subset of Stage C is
    // Stage-D and names the missing Stage C key (not a Stage-C-only shape).
    let d_only = fresh_node(&[]);
    let mut c_subset = strip_stage_d(&d_only);
    c_subset = remove(&c_subset, "matte_size");
    let with_all_d = {
        let mut effect = c_subset;
        for parameter in FILM_GRAIN_STAGE_D_PARAMETER_IDS {
            effect = with_fresh_property(&effect, &fresh, parameter);
        }
        effect
    };
    assert_eq!(
        film_grain_dialect(&with_all_d),
        Err(FilmGrainError::MissingParameter { parameter: "matte_size" })
    );
    invalid(
        &build(&with_all_d).expect_err("Stage C subset + all Stage D must fail"),
        "matte_size",
    );

    // Wrong effect type is still rejected by the dialect helper and no other
    // effect type is interpreted as Grain.
    let other = EffectNode::with_defaults(EffectType::GaussianBlur);
    assert!(!grain_uses_film_grain_dialect(&other));
    assert_eq!(
        film_grain_dialect(&other),
        Err(FilmGrainError::WrongEffectType)
    );
    assert_eq!(
        film_grain_stage_d_from_node(&other, tt(0)),
        Err(FilmGrainError::WrongEffectType)
    );
}

#[test]
fn stage_d_control_validation_fails_closed_for_every_new_key() {
    let definition = effect_definition(&EffectType::Grain).expect("definition");
    let fresh = fresh_node(&[]);
    let check_build = |effect: &EffectNode, parameter: &str, needle: &str| {
        let error = build(effect).expect_err("invalid Stage-D control must fail closed");
        invalid(&error, "film grain");
        invalid(&error, parameter);
        if needle != parameter {
            invalid(&error, needle);
        }
        // The prepared project gate must keep the parameter-named reason rather
        // than falling back to a generic message.
        let prepared_error =
            crate::prepared::validate_effect_schema_in_project(effect, &definition, None)
                .expect_err("prepared gate rejects the invalid Stage-D control");
        invalid(&prepared_error, parameter);
        assert!(crate::film_grain::authored_validation_reason(effect)
            .expect("parameter-named authored reason")
            .contains(parameter));
    };

    // Wrong stored value types via JSON so the typed setter's own validation
    // cannot hide the builder's fail-closed path. All run with the default
    // view = final: preview values are validated even though they are inert.
    for (parameter, value) in [
        ("preset", serde_json::json!({"Bool": true})),
        ("preset", serde_json::json!({"Float": 0.0})),
        ("view", serde_json::json!({"Bool": false})),
        ("view", serde_json::json!({"Float": 1.0})),
        ("preview_center", serde_json::json!({"Float": 128.0})),
        ("preview_center", serde_json::json!({"Enum": "128,128"})),
        ("preview_width", serde_json::json!({"Bool": true})),
        ("preview_width", serde_json::json!({"Enum": "200"})),
        ("preview_height", serde_json::json!({"Int": 200})),
        ("preview_border", serde_json::json!({"Float": 1.0})),
        ("preview_border", serde_json::json!({"Enum": "true"})),
        ("preview_border_color", serde_json::json!({"Float": 1.0})),
        (
            "preview_border_color",
            serde_json::json!({"Vec2": [1.0, 1.0]}),
        ),
    ] {
        let effect = replace(&fresh, parameter, value);
        check_build(&effect, parameter, "unsupported value type");
    }

    // Unknown menu options fail closed by name; no default or option
    // substitution. `custom`/numeric presets and matte/samples view values are
    // not real options in this stage.
    for (parameter, key) in [
        ("preset", "custom"),
        ("preset", "15"),
        ("preset", "eastman_exr_50d_5245_extra"),
        ("view", "matte"),
        ("view", "samples"),
        ("view", "blend"),
    ] {
        let effect = replace(&fresh, parameter, serde_json::json!({"Enum": key}));
        check_build(&effect, parameter, "unknown option");
        invalid(
            &build(&effect).expect_err("unknown option fails"),
            &format!("`{key}`"),
        );
    }
    assert_eq!(FilmGrainPreset::from_key("custom"), None);
    assert_eq!(FilmGrainPreset::from_key("eastman_exr_50d_5245 "), None);
    assert_eq!(FilmGrainView::from_key("matte"), None);
    assert_eq!(FilmGrainView::from_key("samples"), None);

    // preview_center: both axes must be finite; no hard range. Overflowing
    // JSON numbers arrive as +/- infinity (the same representation the other
    // Grain validation tests use for a non-finite stored float).
    for value in [
        serde_json::json!({"Vec2": [1.0e39, 0.0]}),
        serde_json::json!({"Vec2": [0.0, 1.0e39]}),
        serde_json::json!({"Vec2": [-1.0e39, 0.0]}),
        serde_json::json!({"Vec2": [0.0, -1.0e39]}),
    ] {
        let effect = replace(&fresh, "preview_center", value);
        check_build(&effect, "preview_center", "must be finite");
    }
    for (x, y) in [(-1.0e6, 1.0e6), (0.0, 0.0), (2048.0, 5000.0)] {
        let effect = fresh_node(&[("preview_center", vec2(x, y))]);
        assert!(
            build(&effect).is_ok(),
            "preview_center [{x},{y}] has no hard range"
        );
        schema(&effect).expect("finite extreme preview_center validates");
    }

    // preview_width / preview_height: finite inclusive 50..=1024. Bounds are
    // accepted; both sides and non-finite values fail naming the parameter.
    for parameter in ["preview_width", "preview_height"] {
        for bad in [49.999_f64, 49.0, 0.0, -50.0, 1024.001, 5000.0] {
            let effect = replace(&fresh, parameter, serde_json::json!({"Float": bad}));
            check_build(&effect, parameter, "outside its declared range");
        }
        for bad in [1.0e39_f64, -1.0e39_f64] {
            let effect = replace(&fresh, parameter, serde_json::json!({"Float": bad}));
            check_build(&effect, parameter, "must be finite");
        }
        for good in [50.0, 200.0, 1024.0] {
            let effect = fresh_node(&[(parameter, float(good))]);
            assert!(build(&effect).is_ok(), "{parameter}={good} is inclusive");
            assert_eq!(
                film_grain_stage_d_from_node(&effect, tt(0)).unwrap().unwrap().center,
                [128.0, 128.0]
            );
            schema(&effect).expect("in-range preview size validates");
        }
    }

    // preview_border_color: all four components finite and in 0..=1, including
    // the alpha that disables the border at 0 and the RGB that is ignored when
    // preview_border = false.
    for bad in [
        serde_json::json!({"Color": {"r": 1.0e39, "g": 0.5, "b": 0.5, "a": 1.0}}),
        serde_json::json!({"Color": {"r": 0.5, "g": 1.0e39, "b": 0.5, "a": 1.0}}),
        serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": -1.0e39, "a": 1.0}}),
        serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": 0.5, "a": 1.0e39}}),
    ] {
        let effect = replace(&fresh, "preview_border_color", bad);
        check_build(&effect, "preview_border_color", "must be finite");
    }
    for bad in [
        serde_json::json!({"Color": {"r": -0.01, "g": 0.5, "b": 0.5, "a": 1.0}}),
        serde_json::json!({"Color": {"r": 0.5, "g": 1.01, "b": 0.5, "a": 1.0}}),
        serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": -1.0, "a": 1.0}}),
        serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": 0.5, "a": -0.01}}),
        serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": 0.5, "a": 1.01}}),
    ] {
        let effect = replace(&fresh, "preview_border_color", bad);
        check_build(
            &effect,
            "preview_border_color",
            "outside its declared range",
        );
    }
    // 0..=1 is inclusive on all four components; a finite 0-alpha border is
    // valid and simply draws no border.
    for good in [
        rgba(0.0, 0.0, 0.0, 0.0),
        rgba(1.0, 1.0, 1.0, 1.0),
        rgba(0.25, 0.5, 0.75, 0.5),
    ] {
        let effect = fresh_node(&[("preview_border_color", good)]);
        assert!(build(&effect).is_ok());
        schema(&effect).expect("in-range border color validates");
    }
    // The border colour is rejected even with `preview_border = false`.
    let effect = replace(
        &fresh_node(&[("preview_border", boolean(false))]),
        "preview_border_color",
        serde_json::json!({"Color": {"r": 1.5, "g": 0.0, "b": 0.0, "a": 1.0}}),
    );
    check_build(
        &effect,
        "preview_border_color",
        "outside its declared range",
    );
    // The same wrong value and range faults fail closed under view = preview.
    let effect = replace(
        &fresh_node(&[("view", menu("preview"))]),
        "preview_width",
        serde_json::json!({"Float": 1024.5}),
    );
    check_build(&effect, "preview_width", "outside its declared range");
}

// ---------------------------------------------------------------------------
// Final view inertness and preview graph identity
// ---------------------------------------------------------------------------

#[test]
fn stage_d_view_final_ignores_preview_values_while_preview_hashes_the_window() {
    let width = 17u32;
    let height = 11u32;
    let pixels = test_frame(width as usize, height as usize);
    let base = fresh_node(&[]);
    let base_sig = signature(&base);
    let base_pixels = run_plain(&base, &pixels, width, height, tt(0));
    assert!(!plain_compiled(&base, tt(0)).uses_source_grid_observation());
    assert!(preview_window_nodes(&build(&base).expect("base graph")).is_empty());

    // view = final (the default): every preview value is validated and parsed
    // but inert: no node, no hash change, no pixel change.
    let final_changes: &[(&str, PropertyValue)] = &[
        ("preview_center", vec2(-1000.0, 12345.0)),
        ("preview_width", float(50.0)),
        ("preview_width", float(1024.0)),
        ("preview_height", float(50.0)),
        ("preview_height", float(1024.0)),
        ("preview_border", boolean(false)),
        ("preview_border_color", rgba(0.1, 0.2, 0.3, 0.4)),
        ("preset", menu("kodak_vision_500t_5279")),
    ];
    for (parameter, value) in final_changes {
        let effect = fresh_node(&[(parameter, value.clone())]);
        let parsed = film_grain_stage_d_from_node(&effect, tt(0)).unwrap().unwrap();
        assert_eq!(parsed.view, FilmGrainView::Final);
        if *parameter == "preset" {
            assert_ne!(
                signature(&effect),
                base_sig,
                "the output-affecting preset still changes the final graph identity"
            );
        } else {
            assert_eq!(
                signature(&effect),
                base_sig,
                "{parameter} leaves the final graph identity inert"
            );
            assert_eq!(
                run_plain(&effect, &pixels, width, height, tt(0)),
                base_pixels,
                "{parameter} final pixels"
            );
            let graph = build(&effect).expect("final graph");
            assert_eq!(graph.nodes.len(), 2);
            assert!(preview_window_nodes(&graph).is_empty());
        }
    }

    // Parse reflection: non-default center/size/border/color are stored and
    // validated in final view even though they do not affect identity/pixels.
    let nondefault = fresh_node(&[
        ("preview_center", vec2(42.5, 17.25)),
        ("preview_width", float(51.0)),
        ("preview_height", float(1023.0)),
        ("preview_border", boolean(true)),
        ("preview_border_color", rgba(0.1, 0.2, 0.3, 0.4)),
    ]);
    let parsed = film_grain_stage_d_from_node(&nondefault, tt(0)).unwrap().unwrap();
    assert_eq!(parsed.center, [42.5, 17.25]);
    assert_eq!((parsed.width, parsed.height), (51.0, 1023.0));
    assert_eq!(parsed.border, [0.1, 0.2, 0.3, 0.4]);
    assert_eq!(signature(&nondefault), base_sig);
    assert_eq!(
        run_plain(&nondefault, &pixels, width, height, tt(0)),
        base_pixels
    );
    // When preview_border is false the compiled border is [0;4] and the
    // validated colour is only retained by the Stage D snapshot.
    let no_border = film_grain_stage_d_from_node(
        &fresh_node(&[
            ("preview_border", boolean(false)),
            ("preview_border_color", rgba(0.1, 0.2, 0.3, 0.4)),
        ]),
        tt(0),
    )
    .unwrap()
    .unwrap();
    assert_eq!(no_border.border, [0.0; 4]);

    // view = preview with the default non-identity grade emits the generic
    // PreviewWindow node (source + FilmGrain + PreviewWindow = 3 nodes), makes
    // the source-grid observation true and changes graph identity.
    let preview = fresh_node(&[("view", menu("preview"))]);
    let preview_graph = build(&preview).expect("default preview graph");
    assert_eq!(preview_graph.nodes.len(), 3);
    assert_eq!(preview_window_nodes(&preview_graph).len(), 1);
    assert_eq!(
        preview_window_nodes(&preview_graph)[0],
        EffectPreviewWindow::new([128.0, 128.0], [200.0, 200.0], [1.0; 4]).unwrap()
    );
    assert_eq!(film_grain_op_count(&preview), 1);
    let preview_sig = signature(&preview);
    assert_ne!(
        preview_sig, base_sig,
        "view = preview adds the hashed window node"
    );
    let preview_compiled = plain_compiled(&preview, tt(0));
    assert!(preview_compiled.uses_source_grid_observation());
    assert_eq!(preview_compiled.signature_hash(), preview_sig);

    // Each active window control changes the graph identity in preview view:
    // center, width, height, border flag and border colour (with border on).
    for (parameter, value) in [
        ("preview_center", vec2(64.0, 32.0)),
        ("preview_width", float(50.0)),
        ("preview_height", float(300.0)),
        ("preview_border", boolean(false)),
        ("preview_border_color", rgba(0.2, 0.4, 0.6, 0.8)),
    ] {
        let changed = fresh_node(&[("view", menu("preview")), (parameter, value)]);
        assert_ne!(
            signature(&changed),
            preview_sig,
            "active {parameter} in preview view must change graph identity"
        );
    }
    // With the border off, the colour contributes nothing to the compiled
    // window (`border = [0;4]`) and therefore leaves identity unchanged.
    let bare = fresh_node(&[
        ("view", menu("preview")),
        ("preview_border", boolean(false)),
    ]);
    let bare_other_color = fresh_node(&[
        ("view", menu("preview")),
        ("preview_border", boolean(false)),
        ("preview_border_color", rgba(0.2, 0.4, 0.6, 0.8)),
    ]);
    assert_eq!(signature(&bare), signature(&bare_other_color));
    assert_ne!(
        signature(&bare),
        preview_sig,
        "border on vs off changes the window hash"
    );

    // Window geometry is reflected in the node's hash controls exactly:
    // moving the centre or resizing changes the compiled graph identity even
    // when the visible region happens to be covered differently.
    let moved = fresh_node(&[
        ("view", menu("preview")),
        ("preview_center", vec2(128.5, 128.5)),
    ]);
    assert_ne!(signature(&moved), preview_sig);
    // The compiled preview snapshot still validates and parses all seven keys.
    let parsed = film_grain_stage_d_from_node(&moved, tt(0)).unwrap().unwrap();
    assert_eq!(parsed.view, FilmGrainView::Preview);
    assert_eq!(parsed.center, [128.5, 128.5]);
}

#[test]
fn stage_d_preview_window_mixes_inside_rectangle_and_draws_inward_border_alpha() {
    let width = 80u32;
    let height = 64u32;
    let pixels = grid_pixels(width, height);
    let final_effect = fresh_node(&[]);
    let final_pixels = run_plain(&final_effect, &pixels, width, height, tt(0));

    // Integer-aligned 50x50 rectangle at the frame centre: outer bounds
    // [15,7,65,57] and inner bounds [16,8,64,56] give exactly a one-pixel
    // inward ring. Fractional edges are covered by the odd-frame test below.
    let center = [40.0_f32, 32.0_f32];
    let size = [50.0_f32, 50.0_f32];
    let border = [0.2_f32, 0.4, 0.6, 0.5];
    let preview = fresh_node(&[
        ("view", menu("preview")),
        ("preview_center", vec2(center[0], center[1])),
        ("preview_width", float(size[0])),
        ("preview_height", float(size[1])),
        ("preview_border", boolean(true)),
        (
            "preview_border_color",
            rgba(border[0], border[1], border[2], border[3]),
        ),
    ]);
    let graph = build(&preview).expect("preview graph");
    assert_eq!(graph.nodes.len(), 3);
    let windows = preview_window_nodes(&graph);
    assert_eq!(windows.len(), 1);
    let window = windows[0];
    let controls = window.gpu_controls(ImageSampling::UNIT_SQUARE);
    assert_eq!(
        controls[0],
        [15.0, 7.0, 65.0, 57.0],
        "outer bounds are center +- size/2 in sampled-grid pixels"
    );
    assert_eq!(
        controls[1],
        [16.0, 8.0, 64.0, 56.0],
        "inner bounds shrink the rectangle by one inward pixel"
    );
    let actual = run_plain(&preview, &pixels, width, height, tt(0));
    let expected = oracle_preview_rows(
        &pixels,
        &final_pixels,
        width,
        height,
        window,
        ImageSampling::UNIT_SQUARE,
    );
    assert_pixels_bits(&actual, &expected);

    // Outside the rectangle is the untouched original; the inner core is the
    // full final processed pixel; the inward one-pixel ring is border-blended
    // over the processed picture with border alpha 0.5.
    assert_pixels_bits(&actual[..1], &pixels[..1]);
    let core_index = 32 * width as usize + 40;
    assert_eq!(actual[core_index], final_pixels[core_index]);
    assert_ne!(
        final_pixels[core_index], pixels[core_index],
        "core is processed"
    );
    let border_index = 32 * width as usize + 15;
    let processed_picture = final_pixels[border_index];
    let expected_border_rgb = [
        processed_picture[0] * 0.5 + 0.2 * 0.5,
        processed_picture[1] * 0.5 + 0.4 * 0.5,
        processed_picture[2] * 0.5 + 0.6 * 0.5,
    ];
    assert_eq!(&actual[border_index][..3], &expected_border_rgb[..]);
    assert_eq!(
        actual[border_index][3], pixels[border_index][3],
        "alpha unchanged"
    );
    assert!(actual.iter().zip(&pixels).all(|(a, b)| a[3] == b[3]));

    // Border disabled: the same rectangle has no inward ring; interior still
    // gets processed output, exterior stays original, alpha untouched.
    let bare = fresh_node(&[
        ("view", menu("preview")),
        ("preview_center", vec2(center[0], center[1])),
        ("preview_width", float(size[0])),
        ("preview_height", float(size[1])),
        ("preview_border", boolean(false)),
        (
            "preview_border_color",
            rgba(border[0], border[1], border[2], border[3]),
        ),
    ]);
    let bare_graph = build(&bare).expect("bare preview graph");
    let bare_window = preview_window_nodes(&bare_graph)[0];
    assert_eq!(
        bare_window.gpu_controls(ImageSampling::UNIT_SQUARE)[2],
        [0.0; 4]
    );
    let bare_actual = run_plain(&bare, &pixels, width, height, tt(0));
    let bare_expected = oracle_preview_rows(
        &pixels,
        &final_pixels,
        width,
        height,
        bare_window,
        ImageSampling::UNIT_SQUARE,
    );
    assert_pixels_bits(&bare_actual, &bare_expected);
    let ring_index = 32 * width as usize + 15;
    assert_eq!(
        bare_actual[ring_index], final_pixels[ring_index],
        "disabled border leaves processed picture"
    );
    // A zero-alpha border is equivalent to the border being off in pixels.
    let invisible = fresh_node(&[
        ("view", menu("preview")),
        ("preview_center", vec2(center[0], center[1])),
        ("preview_width", float(size[0])),
        ("preview_height", float(size[1])),
        ("preview_border", boolean(true)),
        (
            "preview_border_color",
            rgba(border[0], border[1], border[2], 0.0),
        ),
    ]);
    let invisible_window = preview_window_nodes(&build(&invisible).expect("invisible graph"))[0];
    let invisible_actual = run_plain(&invisible, &pixels, width, height, tt(0));
    assert_eq!(invisible_actual, bare_actual);
    assert_eq!(
        invisible_window.gpu_controls(ImageSampling::UNIT_SQUARE)[2],
        [border[0], border[1], border[2], 0.0]
    );
    assert_eq!(
        invisible_window.gpu_controls(ImageSampling::UNIT_SQUARE)[2][3],
        0.0
    );
    // Alpha remains untouched by border drawing in every variant.
    for frame in [&actual, &bare_actual, &invisible_actual] {
        assert!(frame.iter().zip(&pixels).all(|(a, b)| a[3] == b[3]));
    }
}

#[test]
fn stage_d_preview_maps_source_pixels_through_sampling_and_handles_odd_and_out_of_frame() {
    // Non-square PAR + half-resolution grid: the same source-pixel rectangle
    // must be mapped through `ImageSampling::render_scale()` before mixing.
    let width = 64u32;
    let height = 64u32;
    let pixels = grid_pixels(width, height);
    let sampling = ImageSampling::new(
        SampleAspectRatio::new(4, 3).unwrap(),
        [Rational::new(1, 2), Rational::new(1, 1)],
    )
    .unwrap();
    let center = [64.0_f32, 32.0_f32];
    let size = [60.0_f32, 50.0_f32];
    let preview = fresh_node(&[
        ("view", menu("preview")),
        ("preview_center", vec2(center[0], center[1])),
        ("preview_width", float(size[0])),
        ("preview_height", float(size[1])),
    ]);
    let compiled = plain_compiled(&preview, tt(0));
    let final_pixels =
        run_preview_with_sampling(&fresh_node(&[]), &pixels, width, height, sampling);
    let actual = run_compiled_with_sampling(&compiled, &pixels, width, height, sampling);
    let window = preview_window_nodes(compiled.graph())[0];
    let controls = window.gpu_controls(sampling);
    assert_eq!(
        controls[0],
        [17.0, 7.0, 47.0, 57.0],
        "outer bounds map through render_scale 0.5 x 1.0"
    );
    assert_eq!(controls[1], [17.5, 8.0, 46.5, 56.0]);
    let expected = oracle_preview_rows(&pixels, &final_pixels, width, height, window, sampling);
    assert_pixels_bits(&actual, &expected);
    assert_eq!(
        actual[0], pixels[0],
        "outside the scaled rectangle is original"
    );
    let inside_index = 32 * width as usize + 32;
    assert_eq!(actual[inside_index], final_pixels[inside_index]);
    assert_ne!(final_pixels[inside_index], pixels[inside_index]);
    // Pixel x=17 sits on the outer left edge: outer coverage 1, inner coverage
    // 0.5, so the inward border blends half-way over the processed pixel.
    let boundary_index = 32 * width as usize + 17;
    assert_ne!(actual[boundary_index], pixels[boundary_index]);
    assert_ne!(actual[boundary_index], final_pixels[boundary_index]);

    // Odd, non-square frame with fractional geometry and a border.
    let odd_w = 81u32;
    let odd_h = 61u32;
    let odd_pixels = grid_pixels(odd_w, odd_h);
    let odd_final = run_plain(&fresh_node(&[]), &odd_pixels, odd_w, odd_h, tt(0));
    let odd_preview = fresh_node(&[
        ("view", menu("preview")),
        ("preview_center", vec2(40.6, 30.1)),
        ("preview_width", float(52.3)),
        ("preview_height", float(50.2)),
        ("preview_border", boolean(true)),
        ("preview_border_color", rgba(0.9, 0.8, 0.7, 0.75)),
    ]);
    let odd_actual = run_plain(&odd_preview, &odd_pixels, odd_w, odd_h, tt(0));
    let odd_window = preview_window_nodes(&build(&odd_preview).expect("odd graph"))[0];
    let odd_controls = odd_window.gpu_controls(ImageSampling::UNIT_SQUARE);
    assert!(
        odd_controls[0].iter().any(|value| value.fract() != 0.0),
        "fractional centre/size produces anti-aliased outer coverage"
    );
    assert!(
        odd_controls[1].iter().any(|value| value.fract() != 0.0),
        "fractional centre/size produces anti-aliased inner coverage"
    );
    let odd_expected = oracle_preview_rows(
        &odd_pixels,
        &odd_final,
        odd_w,
        odd_h,
        odd_window,
        ImageSampling::UNIT_SQUARE,
    );
    assert_pixels_bits(&odd_actual, &odd_expected);

    // 1x1 frame: the region covers the lone pixel and still matches the oracle.
    let single = [[0.4_f32, 0.5, 0.6, 0.7]];
    let single_final = run_plain(&fresh_node(&[]), &single, 1, 1, tt(0));
    let single_preview = fresh_node(&[
        ("view", menu("preview")),
        ("preview_center", vec2(0.5, 0.5)),
        ("preview_width", float(50.0)),
        ("preview_height", float(50.0)),
    ]);
    let single_actual = run_plain(&single_preview, &single, 1, 1, tt(0));
    let single_window = preview_window_nodes(&build(&single_preview).expect("single graph"))[0];
    let single_expected = oracle_preview_rows(
        &single,
        &single_final,
        1,
        1,
        single_window,
        ImageSampling::UNIT_SQUARE,
    );
    assert_pixels_bits(&single_actual, &single_expected);
    assert_eq!(single_actual[0], single_final[0]);

    // Out-of-frame centre: the rectangle covers no pixel, so the preview
    // output is the untouched original even though the hashed window node is
    // emitted and the final processed picture differs.
    for center in [(500.0_f32, -300.0_f32), (-5000.0, 0.0)] {
        let away = fresh_node(&[
            ("view", menu("preview")),
            ("preview_center", vec2(center.0, center.1)),
            ("preview_width", float(50.0)),
            ("preview_height", float(50.0)),
        ]);
        let away_actual = run_plain(&away, &odd_pixels, odd_w, odd_h, tt(0));
        assert_pixels_bits(&away_actual, &odd_pixels);
        let graph = build(&away).expect("out-of-frame preview graph");
        assert_eq!(preview_window_nodes(&graph).len(), 1);
        assert_eq!(film_grain_op_count(&away), 1);
    }

    // Inclusive 50 and 1024 preview sizes are accepted and behave like any
    // other valid window (both cover the whole 17x9 frame).
    let small_w = 17u32;
    let small_h = 9u32;
    let small_pixels = grid_pixels(small_w, small_h);
    let small_final = run_plain(&fresh_node(&[]), &small_pixels, small_w, small_h, tt(0));
    let tiny = fresh_node(&[
        ("view", menu("preview")),
        ("preview_center", vec2(8.0, 4.0)),
        ("preview_width", float(50.0)),
        ("preview_height", float(50.0)),
        ("preview_border", boolean(false)),
    ]);
    let tiny_actual = run_plain(&tiny, &small_pixels, small_w, small_h, tt(0));
    assert_eq!(
        tiny_actual, small_final,
        "a 50px window covers the 17x9 frame"
    );
    let huge = fresh_node(&[
        ("view", menu("preview")),
        ("preview_center", vec2(8.0, 4.0)),
        ("preview_width", float(1024.0)),
        ("preview_height", float(1024.0)),
        ("preview_border", boolean(false)),
    ]);
    assert_eq!(
        run_plain(&huge, &small_pixels, small_w, small_h, tt(0)),
        small_final
    );
}

#[test]
fn stage_d_identity_grade_preview_draws_only_a_nonzero_border() {
    let width = 80u32;
    let height = 64u32;
    let pixels = grid_pixels(width, height);
    let identity = fresh_node(&[("intensity", float(0.0))]);
    let identity_final = run_plain(&identity, &pixels, width, height, tt(0));
    assert_eq!(identity_final, pixels);
    assert!(plain_compiled(&identity, tt(0)).graph().is_identity());
    assert_eq!(build(&identity).expect("identity graph").nodes.len(), 1);

    // Identity + view = preview + visible 50x50 border: no FilmGrain op, but the
    // PreviewWindow node compares original with original and paints the box.
    let identity_preview = fresh_node(&[
        ("intensity", float(0.0)),
        ("view", menu("preview")),
        ("preview_center", vec2(40.0, 32.0)),
        ("preview_width", float(50.0)),
        ("preview_height", float(50.0)),
    ]);
    let graph = build(&identity_preview).expect("identity preview graph");
    assert_eq!(
        graph.nodes.len(),
        2,
        "source + PreviewWindow only; no FilmGrain op"
    );
    assert_eq!(film_grain_op_count(&identity_preview), 0);
    assert_eq!(preview_window_nodes(&graph).len(), 1);
    let actual = run_plain(&identity_preview, &pixels, width, height, tt(0));
    let window = preview_window_nodes(&graph)[0];
    let expected = oracle_preview_rows(
        &pixels,
        &pixels,
        width,
        height,
        window,
        ImageSampling::UNIT_SQUARE,
    );
    assert_pixels_bits(&actual, &expected);
    // Core (40,32) is untouched original; the inward ring at x=15 (row 32) is
    // fully covered by the opaque white border over the identity picture.
    let core_index = 32 * width as usize + 40;
    assert_eq!(actual[core_index], pixels[core_index]);
    let ring_index = 32 * width as usize + 15;
    assert_eq!(
        &actual[ring_index][..3],
        &[1.0_f32, 1.0, 1.0][..],
        "the opaque white border fully covers the inward ring over the identity picture"
    );
    assert_eq!(actual[ring_index][3], pixels[ring_index][3]);

    // Identity + preview with border off or alpha 0: no comparison node and
    // the graph stays the identity (matching view=final).
    for params in [
        vec![
            ("intensity", float(0.0)),
            ("view", menu("preview")),
            ("preview_border", boolean(false)),
        ],
        vec![
            ("intensity", float(0.0)),
            ("view", menu("preview")),
            ("preview_border_color", rgba(1.0, 1.0, 1.0, 0.0)),
        ],
    ] {
        let effect = fresh_node(&params);
        let graph = build(&effect).expect("inert preview graph");
        assert_eq!(
            graph.nodes.len(),
            1,
            "no FilmGrain op and no visible border → no node"
        );
        assert!(preview_window_nodes(&graph).is_empty());
        assert!(plain_compiled(&effect, tt(0)).graph().is_identity());
        assert_eq!(run_plain(&effect, &pixels, width, height, tt(0)), pixels);
    }

    // Non-identity preview with border alpha 0 still needs the node to compare
    // original with the processed picture; the border contributes no colour.
    let borderless_preview = fresh_node(&[
        ("view", menu("preview")),
        ("preview_border_color", rgba(1.0, 1.0, 1.0, 0.0)),
        ("preview_center", vec2(40.0, 32.0)),
        ("preview_width", float(50.0)),
        ("preview_height", float(50.0)),
    ]);
    let graph = build(&borderless_preview).expect("borderless preview graph");
    assert_eq!(graph.nodes.len(), 3);
    assert_eq!(preview_window_nodes(&graph).len(), 1);
    let borderless = run_plain(&borderless_preview, &pixels, width, height, tt(0));
    let final_pixels = run_plain(&fresh_node(&[]), &pixels, width, height, tt(0));
    let core_index = 32 * width as usize + 40;
    assert_eq!(borderless[core_index], final_pixels[core_index]);
    assert_eq!(borderless[0], pixels[0]);
}

#[test]
fn stage_d_preview_compares_the_final_output_after_matte_mix() {
    let width = 80u32;
    let height = 40u32;
    let pixels: Vec<[f32; 4]> = (0..width * height)
        .map(|index| {
            let x = (index % width) as f32;
            let y = (index / width) as f32;
            match index % 4 {
                0 => [0.5, 0.5, 0.5, 1.0],
                1 => [0.08 + 0.06 * x, 0.12 + 0.05 * y, 0.2 + 0.04 * x, 1.0],
                2 => [0.9, 0.6, 0.3, 0.75],
                _ => [0.3, 0.7, 0.45, 0.5],
            }
        })
        .collect();
    let stage_c_params: &[(&str, PropertyValue)] = &[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("rgb")),
        ("match_color", rgba(0.5, 0.5, 0.5, 1.0)),
        ("match_tolerance", float(0.1)),
        ("match_softness", float(0.1)),
    ];
    let final_effect = fresh_node(stage_c_params);
    let final_pixels = run_plain(&final_effect, &pixels, width, height, tt(0));
    let original = pixels.clone();
    // The Stage-C matte branch is active and observable in the final output:
    // at least one pixel differs from the original and the matte changes the
    // grain-only result.
    assert_ne!(final_pixels, original);
    assert_ne!(
        final_pixels,
        run_plain(&fresh_node(&[]), &pixels, width, height, tt(0))
    );

    // A 50x50 preview window centred at [40,20] covers x=15..64 and every row
    // of the 80x40 frame (the vertical extent [-5,45] spans the frame).
    let mut preview_params = stage_c_params.to_vec();
    preview_params.extend([
        ("view", menu("preview")),
        ("preview_center", vec2(40.0, 20.0)),
        ("preview_width", float(50.0)),
        ("preview_height", float(50.0)),
        ("preview_border", boolean(false)),
    ]);
    let preview_effect = fresh_node(&preview_params);
    let graph = build(&preview_effect).expect("preview-after-matte graph");
    assert!(graph
        .nodes
        .iter()
        .any(|node| matches!(node.kind, EffectGraphNodeKind::MatteMix { .. })));
    assert_eq!(preview_window_nodes(&graph).len(), 1);
    let actual = run_plain(&preview_effect, &pixels, width, height, tt(0));
    let window = preview_window_nodes(&graph)[0];
    let expected = oracle_preview_rows(
        &pixels,
        &final_pixels,
        width,
        height,
        window,
        ImageSampling::UNIT_SQUARE,
    );
    assert_pixels_bits(&actual, &expected);

    // Interior pixels compare original against the post-MatteMix final output,
    // not the pre-matte grain: the expected final mixed pixels are what appear.
    let inside_a = 2 * width as usize + 40;
    let inside_b = 4 * width as usize + 50;
    assert_eq!(actual[inside_a], final_pixels[inside_a]);
    assert_eq!(actual[inside_b], final_pixels[inside_b]);
    assert_ne!(
        final_pixels[inside_b], pixels[inside_b],
        "a non-matching interior pixel keeps its grained final output"
    );
    assert_eq!(actual[0], pixels[0], "outside the rectangle stays original");
    let border_on = {
        let mut params = preview_params.clone();
        params.push(("preview_border", boolean(true)));
        fresh_node(&params)
    };
    let border_actual = run_plain(&border_on, &pixels, width, height, tt(0));
    let border_window = preview_window_nodes(&build(&border_on).expect("outlined matte graph"))[0];
    assert_pixels_bits(
        &border_actual,
        &oracle_preview_rows(
            &pixels,
            &final_pixels,
            width,
            height,
            border_window,
            ImageSampling::UNIT_SQUARE,
        ),
    );
}

// ---------------------------------------------------------------------------
// Presets: neutral none, profile table, distinctness, hash
// ---------------------------------------------------------------------------

#[test]
fn stage_d_preset_menu_is_clean_room_14_options_with_neutral_none_and_exact_profiles() {
    let expected_keys = [
        "none",
        "eastman_exr_50d_5245",
        "eastman_color_neg_ii_100t_5247",
        "eastman_exr_100t_5248",
        "eastman_color_neg_100t_5254",
        "kodak_vision_200t_5274",
        "kodak_vision_250d_5246",
        "kodak_vision_320t_5277",
        "eastman_color_high_speed_neg_400t_5294",
        "kodak_vision_500t_5279",
        "kodak_expression_500t_5284",
        "eastman_exr_500t_5296",
        "kodak_vision_800t_5289",
        "kodak_sfx_200t",
    ];
    let expected_captions = [
        "无",
        "Eastman EXR 50D (5245)",
        "Eastman Color Neg II 100T (5247)",
        "Eastman EXR 100T (5248)",
        "Eastman Color Neg 100T (5254)",
        "Kodak Vision 200T (5274)",
        "Kodak Vision 250D (5246)",
        "Kodak Vision 320T (5277)",
        "Eastman Color High Speed Neg 400T (5294)",
        "Kodak Vision 500T (5279)",
        "Kodak Expression 500T (5284)",
        "Eastman EXR 500T (5296)",
        "Kodak Vision 800T (5289)",
        "Kodak SFX 200T",
    ];
    // intensity_gain, strength_gain R/G/B, size_gain, from the design table.
    let expected_profiles: [[f32; 5]; 14] = [
        [1.00, 1.00, 1.00, 1.00, 1.00],
        [0.72, 0.70, 0.81, 1.49, 1.46],
        [1.28, 0.76, 0.98, 1.26, 1.47],
        [0.93, 1.19, 0.54, 1.27, 1.44],
        [0.55, 1.24, 0.54, 1.23, 2.39],
        [0.84, 0.67, 0.87, 1.47, 1.52],
        [0.92, 1.27, 0.82, 0.91, 1.43],
        [1.00, 0.79, 0.76, 1.45, 1.57],
        [0.98, 0.81, 0.84, 1.35, 1.45],
        [1.41, 0.91, 0.66, 1.44, 1.54],
        [1.11, 0.62, 0.87, 1.51, 1.67],
        [1.53, 0.85, 0.89, 1.27, 1.43],
        [1.42, 0.85, 0.81, 1.34, 1.59],
        [1.14, 1.03, 0.71, 1.26, 1.42],
    ];
    assert_eq!(FilmGrainPreset::ALL.len(), 14);
    for (index, preset) in FilmGrainPreset::ALL.into_iter().enumerate() {
        assert_eq!(preset.as_key(), expected_keys[index]);
        assert_eq!(preset.caption(), expected_captions[index]);
        assert_eq!(preset.as_u8(), index as u8);
        assert_eq!(FilmGrainPreset::from_key(preset.as_key()), Some(preset));
        let profile = preset.profile();
        let [intensity, red, green, blue, size] = expected_profiles[index];
        assert_eq!(
            profile.intensity_gain,
            intensity,
            "{} intensity_gain",
            preset.as_key()
        );
        assert_eq!(
            profile.strength_gain,
            [red, green, blue],
            "{} strength_gain",
            preset.as_key()
        );
        assert_eq!(profile.size_gain, size, "{} size_gain", preset.as_key());
        assert_eq!(
            profile.pattern_salt,
            (index as u32).wrapping_mul(0x9E37_79B9),
            "{} pattern_salt = index * 0x9E37_79B9",
            preset.as_key()
        );
    }
    assert_eq!(FilmGrainPreset::None.profile().pattern_salt, 0);
    assert_eq!(FilmGrainPreset::None.profile().intensity_gain, 1.0);
    assert_eq!(FilmGrainPreset::None.profile().strength_gain, [1.0; 3]);
    assert_eq!(FilmGrainPreset::None.profile().size_gain, 1.0);
    // Exactly the 14 keys round-trip; anything else is unknown, including a
    // numeric host-code string, a custom preset and a trimmed stock name.
    for unknown in [
        "",
        "custom",
        "14",
        "15",
        "0",
        "unknown",
        "eastman_exr_50d_5245 ",
    ] {
        assert_eq!(FilmGrainPreset::from_key(unknown), None, "{unknown:?}");
    }
    // Profile salts are derived from the semantic index and are all distinct.
    let salts = FilmGrainPreset::ALL
        .map(|preset| preset.profile().pattern_salt)
        .into_iter()
        .collect::<BTreeSet<_>>();
    assert_eq!(salts.len(), 14);
    // Every stock gain is positive and non-neutral (so no profile is the
    // identity and every preset is observably different from none).
    for preset in FilmGrainPreset::ALL.into_iter().skip(1) {
        let profile = preset.profile();
        assert!(profile.intensity_gain > 0.0);
        assert!(profile.strength_gain.iter().all(|gain| *gain > 0.0));
        assert!(profile.size_gain > 0.0);
        assert_ne!(profile.pattern_salt, 0);
        assert!(
            profile.intensity_gain != 1.0
                || profile.strength_gain != [1.0; 3]
                || profile.size_gain != 1.0
        );
    }
}

#[test]
fn stage_d_presets_are_all_distinct_effective_and_match_the_disclosed_kernel_oracle() {
    let width = 19u32;
    let height = 13u32;
    let pixels = test_frame(width as usize, height as usize);
    let none = fresh_node(&[]);
    let none_pixels = run_plain(&none, &pixels, width, height, tt(0));
    let none_grade = node_grade(&none);
    let none_bytes = op_hash_bytes(&EffectRenderOp::FilmGrain { grade: none_grade });
    assert_eq!(
        none_bytes.len(),
        147,
        "none writes the exact old 147-byte hash"
    );
    assert_eq!(none_grade, FilmGrainGrade::default());
    assert_eq!(none_grade.preset(), FilmGrainPreset::None);
    // `none` is the exact oracle too (neutral profile).
    assert_pixels_bits(
        &none_pixels,
        &oracle_default_preset_frame(
            FilmGrainPreset::None,
            false,
            &pixels,
            width as usize,
            height as usize,
        ),
    );

    let mut signatures = BTreeSet::new();
    let mut grades = BTreeSet::new();
    let mut pixel_outputs: Vec<(FilmGrainPreset, Vec<[f32; 4]>)> = Vec::new();
    for preset in FilmGrainPreset::ALL {
        let effect = fresh_node(&[("preset", menu(preset.as_key()))]);
        let grade = node_grade(&effect);
        assert_eq!(grade.preset(), preset);
        assert_eq!(
            grade.parameters(),
            &default_parameters(),
            "preset never overwrites authored controls"
        );
        assert!(
            !grade.is_identity(),
            "every preset keeps the default grade non-identity"
        );
        assert!(
            signatures.insert(signature(&effect)),
            "{} must have a distinct graph identity",
            preset.as_key()
        );
        assert!(
            grades.insert(format!("{grade:?}")),
            "{} must change the compiled grade",
            preset.as_key()
        );

        // The grade's op hash keeps its prefix of neutral control bytes and
        // appends the marker + preset id + five profile fields for non-none.
        let op = EffectRenderOp::FilmGrain { grade };
        let bytes = op_hash_bytes(&op);
        assert_eq!(bytes[0], 197, "FilmGrain hash tag stays 197");
        if preset == FilmGrainPreset::None {
            assert_eq!(bytes, none_bytes, "none adds no hash bytes");
        } else {
            assert_eq!(
                bytes.len(),
                147 + 26,
                "non-none appends 1 + 1 + 4 + 12 + 4 + 4 bytes"
            );
            assert_eq!(
                &bytes[..147],
                &none_bytes[..],
                "authored controls prefix is unchanged"
            );
            let profile = preset.profile();
            let mut suffix = vec![0x01_u8, preset.as_u8()];
            suffix.extend_from_slice(&profile.intensity_gain.to_bits().to_le_bytes());
            for gain in profile.strength_gain {
                suffix.extend_from_slice(&gain.to_bits().to_le_bytes());
            }
            suffix.extend_from_slice(&profile.size_gain.to_bits().to_le_bytes());
            suffix.extend_from_slice(&profile.pattern_salt.to_le_bytes());
            assert_eq!(
                &bytes[147..],
                suffix.as_slice(),
                "{} appended profile bytes",
                preset.as_key()
            );
            assert_ne!(bytes, none_bytes, "{} changes the op hash", preset.as_key());
        }
        assert_eq!(hash_tag(&op), 197, "tag 197 unchanged for every preset");
        assert_eq!(shape_tag(&op), 197, "shape 197 unchanged for every preset");
        assert_eq!(op.estimated_cost(), 2);
        assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);

        let actual = run_plain(&effect, &pixels, width, height, tt(0));
        let expected =
            oracle_default_preset_frame(preset, false, &pixels, width as usize, height as usize);
        assert_pixels_bits(&actual, &expected);
        pixel_outputs.push((preset, actual));
    }
    // All 13 non-neutral presets are pairwise distinct in pixels and each
    // differs from none (pattern salt alone already separates every pair).
    for (left, (left_preset, left_pixels)) in pixel_outputs.iter().enumerate() {
        for (right_preset, right_pixels) in pixel_outputs.iter().skip(left + 1) {
            assert_pixels_bits_differ(
                left_pixels,
                right_pixels,
                &format!("{} vs {}", left_preset.as_key(), right_preset.as_key()),
            );
        }
    }

    // Monochrome uses the shared luma lattice with the preset's pattern salt,
    // intensity_gain and size_gain; the per-channel strength_gain is ignored.
    let mono_none = fresh_node(&[("monochrome", boolean(true))]);
    let mono_none_pixels = run_plain(&mono_none, &pixels, width, height, tt(0));
    assert_pixels_bits(
        &mono_none_pixels,
        &oracle_default_preset_frame(
            FilmGrainPreset::None,
            true,
            &pixels,
            width as usize,
            height as usize,
        ),
    );
    for preset in FilmGrainPreset::ALL.into_iter().skip(1) {
        let effect = fresh_node(&[
            ("preset", menu(preset.as_key())),
            ("monochrome", boolean(true)),
        ]);
        let actual = run_plain(&effect, &pixels, width, height, tt(0));
        let expected =
            oracle_default_preset_frame(preset, true, &pixels, width as usize, height as usize);
        assert_pixels_bits(&actual, &expected);
        assert_ne!(
            actual,
            mono_none_pixels,
            "mono {} differs from mono none",
            preset.as_key()
        );
    }

    // Animated, seeded time stays deterministic under a non-neutral preset.
    let animated_params = FilmGrainParameters {
        animation_speed: 1.0,
        animation_smoothly: 1.0,
        random_seed: 7.0,
        intensity: 2.0,
        ..Default::default()
    };
    let at_two_half =
        FilmGrainGrade::new_with_preset(animated_params, FilmGrainPreset::KodakVision500t5279, 2.5)
            .expect("animated preset grade");
    assert_eq!(
        at_two_half,
        FilmGrainGrade::new_with_preset(animated_params, FilmGrainPreset::KodakVision500t5279, 2.5)
            .unwrap()
    );
    assert_eq!(at_two_half.seed(), 7);
    assert_eq!(
        (at_two_half.sample_index(), at_two_half.next_sample_index()),
        (2, 3)
    );
    assert_eq!(at_two_half.blend_weight(), 0.5);
    let mut first = pixels.clone();
    let mut second = pixels.clone();
    film_grain_frame_f32(&mut first, width as usize, height as usize, &at_two_half).unwrap();
    film_grain_frame_f32(&mut second, width as usize, height as usize, &at_two_half).unwrap();
    assert_eq!(first, second);
    let at_zero =
        FilmGrainGrade::new_with_preset(animated_params, FilmGrainPreset::KodakVision500t5279, 0.0)
            .unwrap();
    let mut zero_frame = pixels.clone();
    film_grain_frame_f32(&mut zero_frame, width as usize, height as usize, &at_zero).unwrap();
    assert_ne!(
        first, zero_frame,
        "different frame time changes the preset grain"
    );
    let none_animated = FilmGrainGrade::new(animated_params, 2.5).unwrap();
    assert_eq!(none_animated.preset(), FilmGrainPreset::None);
    assert_ne!(at_two_half, none_animated);
    assert_ne!(
        op_hash_bytes(&EffectRenderOp::FilmGrain { grade: at_two_half }),
        op_hash_bytes(&EffectRenderOp::FilmGrain { grade: none_animated })
    );

    // Authored controls (including tint, saturation, blend mode and tone
    // weights) are not overwritten: a fully custom parameter row keeps its
    // exact canonical parameters and compiled time state under every preset,
    // and `none` is bit-identical to the Stage-A/B constructor.
    let authored = FilmGrainParameters {
        intensity: 2.5,
        grain_size: 3.25,
        softness: 4.0,
        aspect_ratio: 2.0,
        red_strength: 1.5,
        green_strength: 0.25,
        blue_strength: 2.0,
        red_size: 1.25,
        green_size: 3.0,
        blue_size: 0.5,
        monochrome: false,
        saturation: 0.75,
        tint_amount: 45.0,
        tint_color: [0.9, 0.5, 0.3],
        blend_mode: FilmGrainBlendMode::Screen,
        shadows: 1.5,
        midtones: 0.5,
        highlights: 2.0,
        midpoint: 0.4,
        red_shadows: 1.5,
        red_midtones: 0.5,
        red_highlights: 2.0,
        green_shadows: 0.5,
        green_midtones: 1.5,
        green_highlights: 0.75,
        blue_shadows: 1.25,
        blue_midtones: 0.75,
        blue_highlights: 1.5,
        animation_speed: 0.5,
        animation_smoothly: 1.0,
        random_seed: 7.0,
    };
    let authored_none = FilmGrainGrade::new(authored, 2.5).unwrap();
    for preset in FilmGrainPreset::ALL {
        let grade = FilmGrainGrade::new_with_preset(authored, preset, 2.5).unwrap();
        assert_eq!(
            grade.parameters(),
            &authored,
            "{} preserves authored controls",
            preset.as_key()
        );
        assert_eq!(
            (
                grade.seed(),
                grade.sample_index(),
                grade.next_sample_index()
            ),
            (7, 1, 2)
        );
        assert_eq!(grade.blend_weight(), 0.25);
        assert_eq!(grade.preset(), preset);
        if preset == FilmGrainPreset::None {
            assert_eq!(grade, authored_none);
            assert_eq!(
                op_hash_bytes(&EffectRenderOp::FilmGrain { grade }),
                op_hash_bytes(&EffectRenderOp::FilmGrain { grade: authored_none })
            );
        }
    }
    // Identity rules are unchanged by a preset: zeroing intensity still wins.
    for preset in [FilmGrainPreset::None, FilmGrainPreset::KodakVision800t5289] {
        let grade = FilmGrainGrade::new_with_preset(
            FilmGrainParameters { intensity: 0.0, ..Default::default() },
            preset,
            0.0,
        )
        .unwrap();
        assert!(grade.is_identity());
    }
}

fn assert_pixels_bits_differ(left: &[[f32; 4]], right: &[[f32; 4]], label: &str) {
    assert_eq!(left.len(), right.len());
    assert!(
        left.iter()
            .zip(right)
            .any(|(a, b)| a.iter().zip(b).any(|(a, b)| a.to_bits() != b.to_bits())),
        "{label}: pixel outputs must differ"
    );
}

// ---------------------------------------------------------------------------
// Graph contract, tags, temporal extent and placement
// ---------------------------------------------------------------------------

#[test]
fn stage_d_graph_is_general_dag_cpu_only_and_keeps_film_grain_tag_197() {
    let fresh = fresh_node(&[]);
    let default_compiled = plain_compiled(&fresh, tt(0));
    let default_stage = &default_compiled.stage_bindings()[0];
    assert_eq!(
        default_stage.contract().topology,
        EffectGraphTopology::GeneralDag
    );
    assert_eq!(
        default_stage.contract().execution_modes,
        EffectExecutionModes::CPU_F32
    );
    assert_eq!(
        default_stage.contract().temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(
        default_stage.contract().roi_propagation,
        EffectRoiPropagation::PixelLocal
    );
    assert!(default_compiled.auxiliary_inputs().is_empty());
    assert!(!default_compiled.requires_primary_temporal_execution());
    assert!(!default_compiled.uses_source_grid_observation());
    assert_eq!(default_compiled.graph().nodes.len(), 2);
    // view = final is the ordinary full-frame CPU result; it must not be
    // admitted to GPU, lowered to a GPU plan or execute through the U8 route.
    assert!(
        default_compiled
            .execution_envelope()
            .admit_single_frame_backend(
                EffectProcessingBackend::Gpu,
                EffectWorkingPrecision::Float32,
            )
            .is_err(),
        "Film Grain remains CPU-only"
    );
    assert!(lower_effect_graph_to_gpu_plan(&default_compiled).is_err());
    assert!(
        apply_compiled_effect_graph(&[0u8; 4], 1, 1, &default_compiled, 0).is_err(),
        "Float32-only Stage D"
    );

    // view = preview keeps GeneralDag + CPU_F32 and adds only the generic
    // PreviewWindow node; the stage must not become GPU-admitted or temporal.
    let preview = fresh_node(&[("view", menu("preview"))]);
    let preview_compiled = plain_compiled(&preview, tt(0));
    let preview_stage = &preview_compiled.stage_bindings()[0];
    assert_eq!(
        preview_stage.contract().topology,
        EffectGraphTopology::GeneralDag
    );
    assert_eq!(
        preview_stage.contract().execution_modes,
        EffectExecutionModes::CPU_F32
    );
    assert_eq!(
        preview_stage.contract().temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert!(!preview_compiled.requires_primary_temporal_execution());
    assert!(preview_compiled.uses_source_grid_observation());
    assert!(preview_compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .is_err());
    assert!(lower_effect_graph_to_gpu_plan(&preview_compiled).is_err());
    assert_eq!(preview_compiled.graph().nodes.len(), 3);
    assert!(preview_compiled.auxiliary_inputs().is_empty());

    // The unchanged FilmGrain op keeps its frozen hash/shape pair, cost, zero
    // scratch, requirements and CPU Float32 blocker under every preset.
    for grade in [
        FilmGrainGrade::default(),
        FilmGrainGrade::new_with_preset(
            default_parameters(),
            FilmGrainPreset::EastmanColorNeg100t5254,
            0.0,
        )
        .unwrap(),
    ] {
        let op = EffectRenderOp::FilmGrain { grade };
        assert_eq!(hash_tag(&op), 197);
        assert_eq!(shape_tag(&op), 197);
        assert_eq!(op.estimated_cost(), 2);
        assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
            0
        );
        let requirements = crate::graph::render_op_requirements(&op);
        assert_eq!(requirements.execution_modes, EffectExecutionModes::CPU_F32);
        assert_eq!(
            requirements.roi_from_effect_input,
            EffectRoiPropagation::PixelLocal
        );
        assert_eq!(
            requirements.temporal_input,
            EffectTemporalInputExtent::CURRENT_FRAME
        );
        assert_eq!(requirements.determinism, EffectDeterminism::FrameSeeded);
        assert!(crate::gpu_pipeline::spatial_pass_for(&op).is_none());
        assert_eq!(op.cache_policy(), crate::EffectCachePolicy::FrameDependent);
        assert_eq!(crate::execution::effect_render_op_name(&op), "film_grain");
        assert_eq!(crate::gpu_plan::operation_name(&op), "film_grain");
        assert_eq!(crate::temporal_execution::render_op_name(&op), "film_grain");
        assert!(matches!(
            crate::gpu_plan::lower_point_op(EffectGraphNodeId(0), &op)
                .expect_err("Film Grain has no GPU point lowering"),
            crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "film_grain", .. }
        ));
    }
    // The global ceiling moved once after Stage D: COL-09 owns 203 and COL-01
    // now owns 204, so 205 is next free; FilmGrain's 197 stays below both. No
    // new EffectType was added by Stage D (COL-01 later adds the 191st).
    let builtins = effect_library_types()
        .into_iter()
        .filter(|effect_type| effect_type.key().starts_with("builtin."))
        .collect::<Vec<_>>();
    assert_eq!(builtins.len(), crate::EXPECTED_BUILTIN_COUNT);
    assert_eq!(
        builtins.iter().filter(|kind| *kind == &EffectType::Grain).count(),
        1
    );
    for consumed in [
        1u8, 5, 6, 194, 195, 196, 198, 199, 200, 201, 202, 203, 204, 205,
    ] {
        assert_ne!(
            hash_tag(&EffectRenderOp::FilmGrain { grade: FilmGrainGrade::default() }),
            consumed
        );
        assert_ne!(
            shape_tag(&EffectRenderOp::FilmGrain { grade: FilmGrainGrade::default() }),
            consumed
        );
    }
}

#[test]
fn stage_d_preview_adds_no_history_and_retimed_matte_extent_is_unchanged() {
    let asset = AssetId::new();
    let offset = tt(1);
    let expected_extent = EffectTemporalInputExtent {
        past: EffectTemporalSpan::None,
        future: EffectTemporalSpan::Finite(offset),
    };
    let matte_params: &[(&str, PropertyValue)] = &[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("off")),
        (
            "matte_source",
            PropertyValue::VisualSource(source(asset, offset)),
        ),
        ("matte_channel", menu("alpha")),
    ];
    let retimed_c = stage_c_node(matte_params);
    let mut retimed_d_params = matte_params.to_vec();
    retimed_d_params.push(("view", menu("preview")));
    let retimed_d = fresh_node(&retimed_d_params);

    assert_eq!(
        crate::film_grain::author_time_extent(&retimed_c),
        expected_extent
    );
    assert_eq!(
        crate::film_grain::author_time_extent(&retimed_d),
        expected_extent,
        "the Stage D preview node adds no temporal read; only the retimed matte sets the extent"
    );
    // Preview alone (no retimed matte, no positive mix) is current-frame; a
    // static zero amount with a retimed mask stays current-frame too.
    let plain_preview = fresh_node(&[("view", menu("preview"))]);
    assert_eq!(
        crate::film_grain::author_time_extent(&plain_preview),
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    let zero_amount_preview = fresh_node(&[
        ("blend_amount", float(0.0)),
        ("match_mode", menu("off")),
        (
            "matte_source",
            PropertyValue::VisualSource(source(asset, offset)),
        ),
        ("matte_channel", menu("alpha")),
        ("view", menu("preview")),
    ]);
    assert_eq!(
        crate::film_grain::author_time_extent(&zero_amount_preview),
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    let zero_graph = prepare(&zero_amount_preview, Some(frame_context()))
        .evaluate(tt(1))
        .expect("zero-amount preview evaluates at a later frame");
    assert_eq!(
        zero_graph.stage_bindings()[0].contract().temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert!(zero_graph.auxiliary_inputs().is_empty());

    // Retimed matte + Stage D preview: the per-instance contract keeps the
    // exact finite auxiliary offset and the graph has one auxiliary binding.
    let program = prepare(&retimed_d, Some(frame_context()));
    let at_zero = program.evaluate(TimelineTime::ZERO).expect("evaluate retimed preview at 0");
    let at_one = program.evaluate(tt(1)).expect("evaluate retimed preview at 1");
    for graph in [&at_zero, &at_one] {
        let stage = &graph.stage_bindings()[0];
        assert_eq!(stage.contract().topology, EffectGraphTopology::GeneralDag);
        assert_eq!(
            stage.contract().execution_modes,
            EffectExecutionModes::CPU_F32
        );
        assert_eq!(stage.contract().temporal_input, expected_extent);
        assert!(!stage.primary_history_is_explicit());
        assert_eq!(
            graph.primary_temporal_input_extent().expect("primary extent"),
            EffectTemporalInputExtent::CURRENT_FRAME,
            "an auxiliary retime never becomes primary history"
        );
        assert!(!graph.requires_primary_temporal_execution());
        assert_eq!(graph.auxiliary_inputs().len(), 1);
        assert_eq!(
            graph.auxiliary_source_binding(0).expect("aux binding").reference(),
            source(asset, offset)
        );
    }
    // A current-frame preview with a non-retimed matte has no auxiliary binding
    // and no temporal extent at all.
    let preview_program = prepare(&plain_preview, Some(frame_context()));
    let preview_at_five = preview_program.evaluate(tt(5)).expect("preview at frame 5");
    assert_eq!(
        preview_at_five.stage_bindings()[0].contract().temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(
        preview_at_five.primary_temporal_input_extent().expect("primary extent"),
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert!(!preview_at_five.requires_primary_temporal_execution());
    assert!(preview_at_five.auxiliary_inputs().is_empty());
}

#[test]
fn stage_d_placement_namespacing_keeps_dialect_validation_and_values() {
    let params: &[(&str, PropertyValue)] = &[
        ("preset", menu("kodak_vision_800t_5289")),
        ("view", menu("preview")),
        ("preview_center", vec2(42.5, 24.25)),
        ("preview_width", float(64.0)),
        ("preview_height", float(50.0)),
        ("preview_border", boolean(true)),
        ("preview_border_color", rgba(0.25, 0.5, 0.75, 0.5)),
    ];
    let mut placed = fresh_node(params);
    placed.instantiate_for_clip("颗粒".to_owned());
    assert!(
        placed.properties.iter().all(|(stored_path, _)| *stored_path != path("preset")
            && !stored_path.starts_with("effect.grain.")),
        "clip placement must namespace the Stage D authoring paths"
    );
    assert!(placed.properties.iter().count() == 51);
    assert!(grain_uses_film_grain_dialect(&placed));
    assert_eq!(film_grain_dialect(&placed), Ok(FilmGrainDialect::StageD));
    schema(&placed).expect("placed fresh Stage-D node validates");
    let parsed = film_grain_stage_d_from_node(&placed, tt(0)).unwrap().unwrap();
    assert_eq!(parsed.preset, FilmGrainPreset::KodakVision800t5289);
    assert_eq!(parsed.view, FilmGrainView::Preview);
    assert_eq!(parsed.center, [42.5, 24.25]);
    assert_eq!((parsed.width, parsed.height), (64.0, 50.0));
    assert_eq!(parsed.border, [0.25, 0.5, 0.75, 0.5]);
    let placed_grade = node_grade(&placed);
    assert_eq!(placed_grade.preset(), FilmGrainPreset::KodakVision800t5289);
    let placed_signature = signature(&placed);
    assert_ne!(placed_signature, signature(&fresh_node(&[])));

    // Editing a placed Stage D control resolves by definition-stable identity.
    let mut changed = placed.clone();
    changed
        .set_static_value_by_parameter(&id("preset"), menu("eastman_exr_50d_5245"))
        .expect("set placed preset");
    assert_eq!(
        film_grain_stage_d_from_node(&changed, tt(0)).unwrap().unwrap().preset,
        FilmGrainPreset::EastmanExr50d5245
    );
    assert_ne!(signature(&changed), placed_signature);
    let mut to_final = placed.clone();
    to_final
        .set_static_value_by_parameter(&id("view"), menu("final"))
        .expect("set placed view final");
    assert_eq!(
        film_grain_stage_d_from_node(&to_final, tt(0)).unwrap().unwrap().view,
        FilmGrainView::Final
    );
    assert_eq!(build(&to_final).expect("placed final graph").nodes.len(), 2);

    // Placed preserved Stage C / Stage-A/B / legacy bags keep their dialect,
    // validate and never synthesize the Stage D rows they do not store.
    let mut placed_c = stage_c_node(&[]);
    placed_c.instantiate_for_clip("颗粒".to_owned());
    assert_eq!(film_grain_dialect(&placed_c), Ok(FilmGrainDialect::StageC));
    assert_eq!(film_grain_stage_d_from_node(&placed_c, tt(0)), Ok(None));
    schema(&placed_c).expect("placed Stage-C bag validates");
    let mut placed_ab = stage_ab_node(&[]);
    placed_ab.instantiate_for_clip("颗粒".to_owned());
    assert_eq!(
        film_grain_dialect(&placed_ab),
        Ok(FilmGrainDialect::StageAb)
    );
    assert_eq!(film_grain_stage_d_from_node(&placed_ab, tt(0)), Ok(None));
    schema(&placed_ab).expect("placed Stage-A/B bag validates");
    let mut placed_legacy = legacy_node(&[("amount", float(0.5))]);
    placed_legacy.instantiate_for_clip("颗粒".to_owned());
    assert_eq!(
        film_grain_dialect(&placed_legacy),
        Ok(FilmGrainDialect::Legacy)
    );
    assert!(!grain_uses_film_grain_dialect(&placed_legacy));
    assert_eq!(legacy_op(&placed_legacy), Some(0.5));
    schema(&placed_legacy).expect("placed legacy bag validates");
}

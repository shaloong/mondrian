//! FLM-01 Film Grain Stage C: matte/mask graph wiring, clean-room pixel
//! contracts, contract/routing behavior and host auxiliary seams.
//!
//! Stage C is additive on the existing Float32 `FilmGrain` op: these tests pin
//! the unchanged Stage-A/B default/legacy graph, the 11 new controls and the
//! disclosed Mondrian matte semantics (not an Adobe/Resolve pixel-parity claim).

use std::hash::Hasher;
use std::sync::Arc;

use crate::*;
use mondrian_core::{
    AssetId, Color, ColorFrameAlpha, ImageSampling, Keyframe, PropertyValue, Rational,
    SampleAspectRatio, TimelineTime, TimelineTimeRange, VisualSourceReference, VisualSourceRetime,
    WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;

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

fn hash_tag(op: &EffectRenderOp) -> u8 {
    let mut hasher = RecordingHasher::default();
    op.hash_signature(&mut hasher);
    *hasher.bytes.first().expect("hash tag byte")
}

fn shape_tag(op: &EffectRenderOp) -> u8 {
    crate::heterogeneous_execution::effect_operation_shape_tag(op)
}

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

fn color(r: f32, g: f32, b: f32) -> PropertyValue {
    PropertyValue::Color(Color { r, g, b, a: 1.0 })
}

fn menu(key: &str) -> PropertyValue {
    PropertyValue::Enum(key.to_owned())
}

fn fresh_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::Grain);
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .expect("set fresh Stage C parameter");
    }
    effect
}

/// Removes the seven Stage D and eleven Stage C descriptors while preserving
/// the exact stored authoring paths (including namespaced placed-clip paths),
/// producing the preserved 33-property Stage-A/B bag for compatibility checks.
fn strip_stage_c(effect: &EffectNode) -> EffectNode {
    let mut value = serde_json::to_value(effect).expect("serialize Grain");
    let bag = value["properties"]["properties"].as_object_mut().expect("property map");
    for parameter in FILM_GRAIN_STAGE_D_PARAMETER_IDS
        .into_iter()
        .chain(FILM_GRAIN_STAGE_C_PARAMETER_IDS)
    {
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

fn source(asset: AssetId, offset: TimelineTime) -> VisualSourceReference {
    VisualSourceReference::Asset {
        asset_id: asset,
        retime: VisualSourceRetime { time_offset: offset, ..Default::default() },
    }
}

fn float_view(pixels: &[[f32; 4]], width: u32, height: u32) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(width, height),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    )
}

fn plain_compiled(effect: &EffectNode, time: TimelineTime) -> Arc<CompiledEffectGraph> {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, WS)
        .expect("compile plain Film Grain graph")
}

fn run_plain(
    effect: &EffectNode,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
    time: TimelineTime,
) -> Vec<[f32; 4]> {
    let compiled = plain_compiled(effect, time);
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    apply_compiled_effect_graph_rgba_f32(float_view(pixels, width, height), &compiled, 0)
        .expect("execute plain Film Grain graph")
        .pixels()
        .to_vec()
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

fn run_compiled(
    compiled: &CompiledEffectGraph,
    primary: &[[f32; 4]],
    width: u32,
    height: u32,
    auxiliary: Option<(&[[f32; 4]], u32, u32)>,
) -> Vec<[f32; 4]> {
    let bindings = compiled
        .auxiliary_source_bindings()
        .map(|binding| {
            let (pixels, aux_width, aux_height) =
                auxiliary.expect("compiled graph requires an auxiliary raster");
            AuxiliaryFloatInput {
                slot: binding.slot(),
                raster: AuxiliaryFloatFrame::new(
                    float_view(pixels, aux_width, aux_height),
                    // Center/stretch projection accepts authored-resolution
                    // rasters; MATCH_PRIMARY is only for primary-grid delivery.
                    AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
                ),
            }
        })
        .collect::<Vec<_>>();
    let mut session = EffectExecutionSession::default();
    session
        .apply_compiled_rgba_f32_with_auxiliary(
            float_view(primary, width, height),
            compiled,
            0,
            &bindings,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("execute compiled Film Grain graph")
        .pixels()
        .to_vec()
}

fn run_prepared(
    effect: &EffectNode,
    primary: &[[f32; 4]],
    width: u32,
    height: u32,
    auxiliary: Option<(&[[f32; 4]], u32, u32)>,
    time: TimelineTime,
    frame_context: Option<EffectFrameContext>,
) -> Vec<[f32; 4]> {
    let program = prepare(effect, frame_context);
    let compiled = program.evaluate(time).expect("evaluate prepared Film Grain");
    run_compiled(&compiled, primary, width, height, auxiliary)
}

fn grained(
    effect: &EffectNode,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
    time: TimelineTime,
) -> Vec<[f32; 4]> {
    let grade = film_grain_grade_from_node(effect, time, None)
        .expect("validate Film Grain grade")
        .expect("v2 Film Grain grade");
    let mut out = pixels.to_vec();
    film_grain_frame_f32(&mut out, width as usize, height as usize, &grade).expect("grain kernel");
    out
}

fn stage_snapshot(effect: &EffectNode, time: TimelineTime) -> FilmGrainStageC {
    film_grain_stage_c_from_node(effect, time)
        .expect("validate Stage C")
        .expect("Stage-C bag")
}

fn is_identity_pixel(pixel: &[f32; 4], original: &[f32; 4]) -> bool {
    pixel.iter().zip(original).all(|(a, b)| a.to_bits() == b.to_bits())
}

/// Reference MatteMix arithmetic mirroring the shared CPU matte node.
fn mix_with_weights(
    original: &[[f32; 4]],
    grained_pixels: &[[f32; 4]],
    weights: &[f32],
) -> Vec<[f32; 4]> {
    assert_eq!(original.len(), weights.len());
    let mut out = grained_pixels.to_vec();
    for (index, weight) in weights.iter().enumerate() {
        let weight = weight.clamp(0.0, 1.0);
        if weight == 0.0 {
            continue;
        }
        if weight == 1.0 {
            out[index][..3].copy_from_slice(&original[index][..3]);
            continue;
        }
        for channel in 0..3 {
            out[index][channel] =
                grained_pixels[index][channel] * (1.0 - weight) + original[index][channel] * weight;
        }
    }
    out
}

/// Independent RGB colour-match coverage oracle from the disclosed formula.
fn rgb_match_coverage(
    rgb: [f32; 3],
    reference: [f32; 3],
    tolerance: f32,
    softness: f32,
    invert: bool,
) -> f32 {
    let sample = rgb.map(|value| value.max(0.0));
    let reference = reference.map(|value| value.max(0.0));
    let [r, g, b] = std::array::from_fn(|i| (sample[i] - reference[i]).abs().min(2.0));
    let distance = ((r * r + g * g + b * b) / 3.0).sqrt().min(1.0);
    let weight = if distance <= tolerance {
        1.0
    } else if softness == 0.0 {
        0.0
    } else {
        let t = ((distance - tolerance) / softness).min(1.0);
        1.0 - t * t * (3.0 - 2.0 * t)
    };
    if invert {
        1.0 - weight
    } else {
        weight
    }
}

/// Independent single-channel matte coverage oracle for Red/Green/Blue modes.
fn channel_match_coverage(
    sample: f32,
    reference: f32,
    tolerance: f32,
    softness: f32,
    invert: bool,
) -> f32 {
    let distance = (sample.max(0.0) - reference.max(0.0)).abs().min(1.0);
    let weight = if distance <= tolerance {
        1.0
    } else if softness == 0.0 {
        0.0
    } else {
        let t = ((distance - tolerance) / softness).min(1.0);
        1.0 - t * t * (3.0 - 2.0 * t)
    };
    if invert {
        1.0 - weight
    } else {
        weight
    }
}

/// Hard/soft coverage oracle for the neutral-grey reference used by the match
/// mode discrimination probes. Only the `WS` working-space luminance
/// coefficients are shared with production; every projection is independent.
fn neutral_reference_coverage(
    mode: GrainColorMatchMode,
    rgb: [f32; 3],
    tolerance: f32,
    softness: f32,
    invert: bool,
) -> f32 {
    let rgb = rgb.map(|value| value.max(0.0));
    let maximum = rgb[0].max(rgb[1]).max(rgb[2]);
    let minimum = rgb[0].min(rgb[1]).min(rgb[2]);
    let chroma = maximum - minimum;
    let luma = if maximum > 0.0 {
        let normalized = rgb.map(|value| value / maximum);
        let [kr, kg, kb] = WS.luminance_coefficients();
        (normalized[0] * kr + normalized[1] * kg + normalized[2] * kb).min(1.0) * maximum
    } else {
        0.0
    };
    let reference = [0.5_f32, 0.5, 0.5];
    let distance = match mode {
        GrainColorMatchMode::Off => return 0.0,
        GrainColorMatchMode::Rgb => {
            let [r, g, b] = std::array::from_fn(|i| (rgb[i] - reference[i]).abs().min(2.0));
            ((r * r + g * g + b * b) / 3.0).sqrt().min(1.0)
        }
        GrainColorMatchMode::Hue => {
            if chroma <= f32::EPSILON {
                0.0
            } else {
                1.0
            }
        }
        GrainColorMatchMode::Chroma => chroma.min(1.0),
        GrainColorMatchMode::Luminance => (luma - 0.5).abs().min(1.0),
        GrainColorMatchMode::Red => (rgb[0] - 0.5).abs().min(1.0),
        GrainColorMatchMode::Green => (rgb[1] - 0.5).abs().min(1.0),
        GrainColorMatchMode::Blue => (rgb[2] - 0.5).abs().min(1.0),
    };
    let weight = if distance <= tolerance {
        1.0
    } else if softness == 0.0 {
        0.0
    } else {
        let t = ((distance - tolerance) / softness).min(1.0);
        1.0 - t * t * (3.0 - 2.0 * t)
    };
    if invert {
        1.0 - weight
    } else {
        weight
    }
}

fn assert_pixels_close(actual: &[[f32; 4]], expected: &[[f32; 4]], tolerance: f32) {
    assert_eq!(actual.len(), expected.len());
    for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
        for channel in 0..4 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= tolerance,
                "pixel {index} channel {channel}: actual {actual:?} expected {expected:?}"
            );
        }
    }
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

fn frame_context() -> EffectFrameContext {
    EffectFrameContext::new(
        Rational::FPS_25,
        EffectProjectGeometry::new(64, 64, SampleAspectRatio::SQUARE).expect("geometry"),
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(2, 1).expect("2s"))
            .expect("range"),
    )
    .expect("frame context")
}

fn grid_pixels(width: u32, height: u32) -> Vec<[f32; 4]> {
    (0..width * height)
        .map(|index| {
            let x = (index % width) as f32;
            let y = (index / width) as f32;
            let alpha = match index % 11 {
                0 => 0.0,
                3 => 0.25,
                7 => 0.5,
                _ => 1.0,
            };
            [
                0.07 + 0.09 * x + 0.015 * y,
                0.13 + 0.06 * y + 0.02 * x,
                0.21 + 0.04 * (x + y),
                alpha,
            ]
        })
        .collect()
}

fn premultiplied_sample(sample: [f32; 4]) -> [f32; 4] {
    let alpha = sample[3].clamp(0.0, 1.0);
    [
        sample[0] * alpha,
        sample[1] * alpha,
        sample[2] * alpha,
        alpha,
    ]
}

/// Channel coverage from a premultiplied sample, mirroring Set Matte's
/// disclosed extraction: 0.299/0.587/0.114 luminance on associated RGB (not
/// Rec.709 and not straight RGB), alpha, then post-extraction inversion.
fn set_matte_coverage_from_associated(sample: [f32; 4], channel: FilmGrainMatteChannel) -> f32 {
    let (coverage, invert) = match channel {
        FilmGrainMatteChannel::Intensity => (
            (0.299 * sample[0] + 0.587 * sample[1] + 0.114 * sample[2]).clamp(0.0, 1.0),
            false,
        ),
        FilmGrainMatteChannel::Alpha => (sample[3].clamp(0.0, 1.0), false),
        FilmGrainMatteChannel::InvertedIntensity => (
            (0.299 * sample[0] + 0.587 * sample[1] + 0.114 * sample[2]).clamp(0.0, 1.0),
            true,
        ),
        FilmGrainMatteChannel::InvertedAlpha => (sample[3].clamp(0.0, 1.0), true),
    };
    if invert {
        1.0 - coverage
    } else {
        coverage
    }
}

/// Exact-texel centered projection oracle: `offset = (primary - aux + 1).div_euclid(2)`,
/// integer texels inside, transparent outside. Returns per-pixel matte coverage.
fn center_layer_weights(
    primary_width: u32,
    primary_height: u32,
    aux_width: u32,
    aux_height: u32,
    auxiliary: &[[f32; 4]],
    channel: FilmGrainMatteChannel,
) -> Vec<f32> {
    let offset_x = (i64::from(primary_width) - i64::from(aux_width) + 1).div_euclid(2);
    let offset_y = (i64::from(primary_height) - i64::from(aux_height) + 1).div_euclid(2);
    let mut weights = Vec::with_capacity((primary_width * primary_height) as usize);
    for y in 0..primary_height {
        for x in 0..primary_width {
            let aux_x = i64::from(x) - offset_x;
            let aux_y = i64::from(y) - offset_y;
            let sample = if (0..i64::from(aux_width)).contains(&aux_x)
                && (0..i64::from(aux_height)).contains(&aux_y)
            {
                auxiliary[(aux_y as u32 * aux_width + aux_x as u32) as usize]
            } else {
                [0.0; 4]
            };
            weights.push(set_matte_coverage_from_associated(
                premultiplied_sample(sample),
                channel,
            ));
        }
    }
    weights
}

/// Bilinear stretched projection oracle: primary pixel centres normalized by
/// the primary frame, sampled against associated auxiliary taps, transparent
/// outside the auxiliary raster, then Set Matte extraction/inversion.
fn stretch_layer_weights(
    primary_width: u32,
    primary_height: u32,
    aux_width: u32,
    aux_height: u32,
    auxiliary: &[[f32; 4]],
    channel: FilmGrainMatteChannel,
) -> Vec<f32> {
    let mut weights = Vec::with_capacity((primary_width * primary_height) as usize);
    for y in 0..primary_height {
        for x in 0..primary_width {
            let uv = [
                (x as f32 + 0.5) / primary_width as f32,
                (y as f32 + 0.5) / primary_height as f32,
            ];
            let sx = uv[0] * aux_width as f32 - 0.5;
            let sy = uv[1] * aux_height as f32 - 0.5;
            let x0 = sx.floor() as i64;
            let y0 = sy.floor() as i64;
            let fx = sx - sx.floor();
            let fy = sy - sy.floor();
            let tap_weights = [
                (1.0 - fx) * (1.0 - fy),
                fx * (1.0 - fy),
                (1.0 - fx) * fy,
                fx * fy,
            ];
            let offsets = [(0, 0), (1, 0), (0, 1), (1, 1)];
            let mut sample = [0.0_f32; 4];
            for (weight, (dx, dy)) in tap_weights.into_iter().zip(offsets) {
                if weight == 0.0 {
                    continue;
                }
                let tx = x0 + dx;
                let ty = y0 + dy;
                if (0..i64::from(aux_width)).contains(&tx)
                    && (0..i64::from(aux_height)).contains(&ty)
                {
                    let texel = premultiplied_sample(
                        auxiliary[(ty as u32 * aux_width + tx as u32) as usize],
                    );
                    for component in 0..4 {
                        sample[component] += texel[component] * weight;
                    }
                }
            }
            weights.push(set_matte_coverage_from_associated(sample, channel));
        }
    }
    weights
}

// ---------------------------------------------------------------------------
// Contracts, defaults and inert branches
// ---------------------------------------------------------------------------

#[test]
fn stage_c_graph_contracts_are_general_dag_cpu_and_gpu_and_preserve_stage_ab_linear_chain() {
    let fresh = fresh_node(&[]);
    let stage_ab = strip_stage_c(&fresh);
    assert_eq!(film_grain_dialect(&stage_ab), Ok(FilmGrainDialect::StageAb));

    let ab_program = prepare(&stage_ab, None);
    let ab_graph = ab_program.evaluate(tt(0)).expect("evaluate Stage-A/B");
    let ab_stage = &ab_graph.stage_bindings()[0];
    assert_eq!(
        ab_stage.contract().topology,
        EffectGraphTopology::LinearChain,
        "preserved Stage-A/B bags keep the static linear-chain Grain contract"
    );
    assert_eq!(
        ab_stage.contract().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        ab_stage.contract().temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(
        ab_stage.contract().roi_propagation,
        EffectRoiPropagation::PixelLocal
    );

    let sc_program = prepare(&fresh, None);
    let sc_graph = sc_program.evaluate(tt(0)).expect("evaluate fresh Stage C");
    let sc_stage = &sc_graph.stage_bindings()[0];
    assert_eq!(
        sc_stage.contract().topology,
        EffectGraphTopology::GeneralDag,
        "a Stage-C bag opts into GeneralDag per instance"
    );
    assert_eq!(
        sc_stage.contract().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "a Stage C bag retains both Float32 execution modes"
    );
    assert_eq!(sc_graph.graph().nodes.len(), 2);
    assert_eq!(
        sc_stage.contract().roi_propagation,
        EffectRoiPropagation::PixelLocal
    );
    assert_eq!(sc_graph.auxiliary_inputs().len(), 0);
    assert!(!sc_graph.requires_primary_temporal_execution());

    // Active matte with blur: actual emitted requirements narrow the stage
    // contract instead of inheriting a static Grain ROI.
    let active = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("matte_blur", float(2.0)),
        ("match_mode", menu("rgb")),
    ]);
    let active_program = prepare(&active, None);
    let active_graph = active_program.evaluate(tt(0)).expect("evaluate active Stage C");
    let active_stage = &active_graph.stage_bindings()[0];
    assert_eq!(
        active_stage.contract().topology,
        EffectGraphTopology::GeneralDag
    );
    assert_eq!(
        active_stage.contract().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_ne!(
        active_stage.contract().roi_propagation,
        EffectRoiPropagation::PixelLocal,
        "the active Qualifier/MatteFeather DAG requires a real input halo or full frame"
    );
    assert_eq!(
        active_graph.execution_envelope().aggregate().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert!(
        active_graph
            .execution_envelope()
            .admit_single_frame_backend(
                EffectProcessingBackend::Gpu,
                EffectWorkingPrecision::Float32
            )
            .is_ok(),
        "active Stage C matte nodes admit GPU Float32"
    );
    assert!(
        lower_effect_graph_to_gpu_plan(&active_graph).is_err(),
        "the complete matte graph cannot be flattened to one point chain"
    );
    assert!(
        apply_compiled_effect_graph(&[0u8; 4], 1, 1, &active_graph, 0).is_err(),
        "active Stage C stays Float32-only"
    );
    // The unchanged FilmGrain op keeps its frozen hash/shape pair.
    let op = EffectRenderOp::FilmGrain { grade: FilmGrainGrade::default() };
    assert_eq!(hash_tag(&op), 197);
    assert_eq!(shape_tag(&op), 197);
    assert_eq!(op.estimated_cost(), 2);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
}

#[test]
fn stage_c_default_zero_amount_and_absent_branches_are_stage_b_exact() {
    let width = 7u32;
    let height = 5u32;
    let pixels: Vec<[f32; 4]> = (0..width * height)
        .map(|index| {
            let x = (index % width) as f32;
            let y = (index / width) as f32;
            let alpha = match index % 7 {
                0 => 0.0,
                2 => 0.25,
                5 => 0.5,
                _ => 1.0,
            };
            [
                0.05 + 0.11 * x,
                0.15 + 0.09 * y,
                0.35 + 0.04 * (x + y),
                alpha,
            ]
        })
        .collect();
    let fresh = fresh_node(&[]);
    let stage_ab = strip_stage_c(&fresh);
    let default_grained = grained(&fresh, &pixels, width, height, tt(0));
    let fresh_graph = plain_compiled(&fresh, tt(0));
    assert_eq!(fresh_graph.graph().nodes.len(), 2);
    assert_eq!(
        fresh_graph.signature_hash(),
        plain_compiled(&stage_ab, tt(0)).signature_hash(),
        "fresh Stage-C defaults equal the Stage-B default graph"
    );
    let fresh_pixels = run_plain(&fresh, &pixels, width, height, tt(0));
    assert_eq!(fresh_pixels, default_grained);
    assert_eq!(
        fresh_pixels,
        run_plain(&stage_ab, &pixels, width, height, tt(0)),
        "fresh Stage-C default pixels equal the preserved Stage-A/B bag"
    );
    // blend_amount = 0 leaves every other Stage C control inert, including a
    // bound retimed layer whose raster is unavailable. No external input or
    // matte node is emitted or resolved.
    let zero_amount = fresh_node(&[
        ("blend_amount", float(0.0)),
        ("matte_combination", menu("screen")),
        ("matte_blur", float(50.0)),
        ("match_mode", menu("hue")),
        ("match_color", color(0.2, 0.7, 0.9)),
        ("match_tolerance", float(0.6)),
        ("match_softness", float(0.6)),
        ("match_invert", boolean(true)),
        (
            "matte_source",
            PropertyValue::VisualSource(source(AssetId::new(), tt(1))),
        ),
        ("matte_channel", menu("inverted_alpha")),
        ("matte_size", menu("stretch")),
    ]);
    assert_eq!(stage_snapshot(&zero_amount, tt(0)).blend_amount, 0.0);
    let zero_graph = plain_compiled(&zero_amount, tt(0));
    assert_eq!(
        zero_graph.signature_hash(),
        fresh_graph.signature_hash(),
        "amount 0 emits no matte nodes even when other controls look active"
    );
    assert_eq!(zero_graph.graph().nodes.len(), 2);
    assert!(zero_graph.auxiliary_inputs().is_empty());
    assert_eq!(
        run_plain(&zero_amount, &pixels, width, height, tt(0)),
        default_grained
    );

    // Amount > 0 with no colour match and no bound layer is all-black matte:
    // Amount is not global opacity and every other Stage C control is inert.
    let absent_branches = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("matte_combination", menu("screen")),
        ("matte_blur", float(10.0)),
        ("match_mode", menu("off")),
        ("match_color", color(0.1, 0.2, 0.3)),
        ("match_tolerance", float(0.9)),
        ("match_softness", float(0.9)),
        ("match_invert", boolean(true)),
        ("matte_channel", menu("alpha")),
        ("matte_size", menu("stretch")),
    ]);
    let absent_graph = plain_compiled(&absent_branches, tt(0));
    assert_eq!(
        absent_graph.signature_hash(),
        fresh_graph.signature_hash(),
        "off + unbound produces the Stage-B graph exactly, regardless of Amount"
    );
    assert_eq!(absent_graph.graph().nodes.len(), 2);
    assert_eq!(
        run_plain(&absent_branches, &pixels, width, height, tt(0)),
        default_grained,
        "the default matte is all black; no full-matte fallback is synthesized"
    );

    // With the default RGB mode, Amount alone becomes observable: one pixel
    // matches the default 0.5 grey exactly, one is far away. 0% is Stage B,
    // 50% mixes half the original, 100% restores the matched original RGB.
    let default_match_pixels = [[0.55, 0.55, 0.55, 0.75], [0.2, 0.3, 0.4, 0.8]];
    let amount_zero = fresh_node(&[("blend_amount", float(0.0))]);
    let amount_half = fresh_node(&[("blend_amount", float(50.0))]);
    let amount_full = fresh_node(&[("blend_amount", float(100.0))]);
    let grained_default = grained(&amount_zero, &default_match_pixels, 2, 1, tt(0));
    assert_eq!(
        run_plain(&amount_zero, &default_match_pixels, 2, 1, tt(0)),
        grained_default
    );
    let half = run_plain(&amount_half, &default_match_pixels, 2, 1, tt(0));
    let expected_half = mix_with_weights(&default_match_pixels, &grained_default, &[0.5, 0.0]);
    assert_eq!(
        half, expected_half,
        "amount 50 restores half of a full matte"
    );
    let full = run_plain(&amount_full, &default_match_pixels, 2, 1, tt(0));
    assert_eq!(full[0][..3], default_match_pixels[0][..3]);
    assert_eq!(full[0][3], default_match_pixels[0][3]);
    assert_eq!(full[1], grained_default[1]);
    assert_eq!(
        run_plain(&fresh, &pixels, width, height, tt(0)),
        default_grained,
        "explicit 0% equals the default fresh node"
    );
}

// ---------------------------------------------------------------------------
// Colour-key matte: formula golden, tolerance/softness/invert/colour shifts
// ---------------------------------------------------------------------------

#[test]
fn stage_c_color_matte_golden_matches_the_disclosed_formula_bit_exact() {
    let effect = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("matte_combination", menu("screen")),
        ("matte_blur", float(0.0)),
        ("match_mode", menu("rgb")),
        ("match_color", color(0.25, 0.5, 0.75)),
        ("match_tolerance", float(0.1)),
        ("match_softness", float(0.25)),
        ("match_invert", boolean(false)),
        ("matte_channel", menu("alpha")),
        ("matte_size", menu("stretch")),
    ]);
    let pixels = vec![
        [0.25, 0.5, 0.75, 1.0],
        [0.35, 0.5, 0.75, 1.0],
        [0.55, 0.6, 0.85, 1.0],
        [0.6, 0.6, 0.6, 1.0],
        [0.0, 0.5, 0.75, 1.0],
        [1.4, 0.5, 0.75, 1.0],
        [-0.3, -0.1, 0.4, 1.0],
        [0.25, 0.25, 0.25, 0.5],
        [1.8, -0.4, 0.9, 0.75],
    ];
    let grained_pixels = grained(&effect, &pixels, 3, 3, tt(0));
    let snapshot = stage_snapshot(&effect, tt(0));
    let weights = pixels
        .iter()
        .map(|pixel| {
            rgb_match_coverage(
                [pixel[0], pixel[1], pixel[2]],
                snapshot.match_color,
                snapshot.match_tolerance,
                snapshot.match_softness,
                snapshot.match_invert,
            )
        })
        .collect::<Vec<_>>();
    assert!(weights.contains(&1.0));
    assert!(weights.contains(&0.0));
    assert!(
        weights.iter().any(|weight| *weight > 0.0 && *weight < 1.0),
        "the probe set must include a soft-ramp partial coverage"
    );
    let expected = mix_with_weights(&pixels, &grained_pixels, &weights);
    let actual = run_plain(&effect, &pixels, 3, 3, tt(0));
    assert_pixels_bits(&actual, &expected);
    for (index, original) in pixels.iter().enumerate() {
        assert_eq!(
            actual[index][3], original[3],
            "alpha is never changed by the matte"
        );
        if weights[index] == 1.0 {
            assert!(
                is_identity_pixel(&actual[index], original),
                "full matte white restores the exact original RGBA"
            );
        }
        if weights[index] == 0.0 {
            assert_eq!(
                actual[index], grained_pixels[index],
                "black matte leaves the Stage-B grain pixels exact"
            );
        }
    }
    assert!(
        actual.iter().all(|pixel| pixel[..3].iter().all(|channel| channel.is_finite())),
        "finite HDR/negative inputs stay finite under the matte"
    );

    // Dropping Amount to 50% scales the same matte coverage (the golden
    // obligation is the exact MatteMix order, not merely a final clamp).
    let half_effect = fresh_node(&[
        ("blend_amount", float(50.0)),
        ("match_mode", menu("rgb")),
        ("match_color", color(0.25, 0.5, 0.75)),
        ("match_tolerance", float(0.1)),
        ("match_softness", float(0.25)),
    ]);
    let half = run_plain(&half_effect, &pixels, 3, 3, tt(0));
    let half_weights = weights.iter().map(|weight| weight * 0.5).collect::<Vec<_>>();
    let expected_half = mix_with_weights(&pixels, &grained_pixels, &half_weights);
    for (index, (actual, expected)) in half.iter().zip(&expected_half).enumerate() {
        for channel in 0..4 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= 1.0e-6,
                "50% pixel {index} channel {channel}: {actual:?} != {expected:?}"
            );
        }
    }
}

#[test]
fn stage_c_color_match_tolerance_softness_invert_and_reference_shift() {
    // Red-channel matching on a two-pixel frame: 0.525 is inside both
    // tolerances, 0.625 sits exactly on the 0.125 boundary.
    let pixels = [[0.525, 0.5, 0.5, 0.8], [0.625, 0.5, 0.5, 0.6]];
    let base = [
        ("blend_amount", float(100.0)),
        ("match_mode", menu("red")),
        ("match_color", color(0.5, 0.5, 0.5)),
        ("match_softness", float(0.0)),
    ];
    let with_tolerance = |tolerance: f32| {
        let mut params = base.to_vec();
        params.push(("match_tolerance", float(tolerance)));
        fresh_node(&params)
    };
    assert_eq!(channel_match_coverage(0.625, 0.5, 0.125, 0.0, false), 1.0);
    assert_eq!(channel_match_coverage(0.625, 0.5, 0.12, 0.0, false), 0.0);
    let grained_t125 = grained(&with_tolerance(0.125), &pixels, 2, 1, tt(0));
    let boundary = run_plain(&with_tolerance(0.125), &pixels, 2, 1, tt(0));
    assert_eq!(
        boundary,
        mix_with_weights(&pixels, &grained_t125, &[1.0, 1.0]),
        "distance == tolerance is inclusive (both pixels restore original RGB)"
    );
    for index in 0..2 {
        assert_eq!(boundary[index][..3], pixels[index][..3]);
        assert_eq!(boundary[index][3], pixels[index][3]);
    }
    let below = run_plain(&with_tolerance(0.12), &pixels, 2, 1, tt(0));
    let grained_below = grained(&with_tolerance(0.12), &pixels, 2, 1, tt(0));
    assert_eq!(
        below,
        mix_with_weights(&pixels, &grained_below, &[1.0, 0.0]),
        "just below the boundary the second pixel stays grained"
    );
    assert_eq!(below[0][..3], pixels[0][..3]);
    assert_eq!(below[1], grained_below[1]);

    // Softness ramp vs hard cutoff: distance 0.125 with tolerance 0 and
    // softness 0.25 yields t = 0.5 and smoothstep weight exactly 0.5. Softness
    // 0 gives a hard zero, while the exact reference remains fully covered.
    let ramp_pixels = [[0.625, 0.5, 0.5, 1.0], [0.5, 0.5, 0.5, 1.0]];
    let soft = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("red")),
        ("match_color", color(0.5, 0.5, 0.5)),
        ("match_tolerance", float(0.0)),
        ("match_softness", float(0.25)),
    ]);
    let grained_soft = grained(&soft, &ramp_pixels, 2, 1, tt(0));
    let actual_soft = run_plain(&soft, &ramp_pixels, 2, 1, tt(0));
    let expected_soft = mix_with_weights(&ramp_pixels, &grained_soft, &[0.5, 1.0]);
    assert_eq!(
        actual_soft, expected_soft,
        "softness 0.25 gives an exact half mix at d = 0.125"
    );
    assert_eq!(actual_soft[1][..3], ramp_pixels[1][..3]);
    assert_ne!(
        actual_soft[0], grained_soft[0],
        "the soft ramp must actually move the pixel"
    );
    let hard = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("red")),
        ("match_color", color(0.5, 0.5, 0.5)),
        ("match_tolerance", float(0.0)),
        ("match_softness", float(0.0)),
    ]);
    assert_eq!(
        run_plain(&hard, &ramp_pixels, 2, 1, tt(0)),
        mix_with_weights(
            &ramp_pixels,
            &grained(&hard, &ramp_pixels, 2, 1, tt(0)),
            &[0.0, 1.0]
        ),
        "softness 0 is the hard cutoff"
    );

    // Invert is an exact complement of the match coverage, but only when the
    // branch exists: with match_mode off and no layer it stays inert.
    let invert_pixels = [[0.525, 0.5, 0.5, 1.0], [0.625, 0.5, 0.5, 1.0]];
    let normal = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("red")),
        ("match_color", color(0.5, 0.5, 0.5)),
        ("match_tolerance", float(0.05)),
        ("match_softness", float(0.0)),
        ("match_invert", boolean(false)),
    ]);
    let inverted = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("red")),
        ("match_color", color(0.5, 0.5, 0.5)),
        ("match_tolerance", float(0.05)),
        ("match_softness", float(0.0)),
        ("match_invert", boolean(true)),
    ]);
    let normal_grained = grained(&normal, &invert_pixels, 2, 1, tt(0));
    let inverted_grained = grained(&inverted, &invert_pixels, 2, 1, tt(0));
    assert_eq!(
        run_plain(&normal, &invert_pixels, 2, 1, tt(0)),
        mix_with_weights(&invert_pixels, &normal_grained, &[1.0, 0.0])
    );
    let observed_inverted = run_plain(&inverted, &invert_pixels, 2, 1, tt(0));
    assert_eq!(
        observed_inverted,
        mix_with_weights(&invert_pixels, &inverted_grained, &[0.0, 1.0]),
        "inverted coverage is the complement: unmatched pixel restores, matched stays grained"
    );
    assert_eq!(observed_inverted[0], inverted_grained[0]);
    assert_eq!(observed_inverted[1][..3], invert_pixels[1][..3]);

    let off_with_invert = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("off")),
        ("match_invert", boolean(true)),
    ]);
    let off_graph = plain_compiled(&off_with_invert, tt(0));
    assert_eq!(off_graph.graph().nodes.len(), 2);
    assert_eq!(
        run_plain(&off_with_invert, &invert_pixels, 2, 1, tt(0)),
        grained(&off_with_invert, &invert_pixels, 2, 1, tt(0)),
        "invert remains inert when the colour branch is off and no layer is bound"
    );

    // Shifting the matching colour flips coverage: 0.6 grey is within 0.12 of
    // the default 0.5 reference but far from a 0.4 reference.
    let shifted_pixels = [[0.6, 0.6, 0.6, 1.0]];
    let original_reference = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("rgb")),
        ("match_color", color(0.5, 0.5, 0.5)),
        ("match_tolerance", float(0.12)),
        ("match_softness", float(0.0)),
    ]);
    let shifted_reference = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("rgb")),
        ("match_color", color(0.4, 0.4, 0.4)),
        ("match_tolerance", float(0.12)),
        ("match_softness", float(0.0)),
    ]);
    assert_eq!(
        run_plain(&original_reference, &shifted_pixels, 1, 1, tt(0))[0][..3],
        shifted_pixels[0][..3]
    );
    assert_eq!(
        run_plain(&shifted_reference, &shifted_pixels, 1, 1, tt(0))[0],
        grained(&shifted_reference, &shifted_pixels, 1, 1, tt(0))[0]
    );
}

#[test]
fn stage_c_all_eight_match_modes_are_distinct_and_off_omits_the_branch() {
    let probes = [
        [0.50, 0.50, 0.50, 1.0],
        [0.90, 0.90, 0.90, 1.0],
        [0.52, 0.50, 0.50, 1.0],
        [0.58, 0.57, 0.57, 1.0],
        [0.57, 0.485, 0.485, 1.0],
        [0.485, 0.57, 0.485, 1.0],
        [0.485, 0.485, 0.57, 1.0],
        [0.48, 0.58, 0.48, 1.0],
        [0.515, 0.56, 0.515, 1.0],
        [0.60, 0.50, 0.50, 1.0],
        [0.50, 0.60, 0.50, 1.0],
        [0.50, 0.50, 0.60, 1.0],
    ];
    let tolerance = 0.05;
    let softness = 0.0;
    let reference = [0.5, 0.5, 0.5];
    let mut outputs = Vec::new();
    let mut names = Vec::new();
    for mode in GrainColorMatchMode::ALL {
        let effect = fresh_node(&[
            ("blend_amount", float(100.0)),
            ("match_mode", menu(mode.key())),
            (
                "match_color",
                color(reference[0], reference[1], reference[2]),
            ),
            ("match_tolerance", float(tolerance)),
            ("match_softness", float(softness)),
            ("match_invert", boolean(false)),
        ]);
        let grained_pixels = grained(&effect, &probes, 12, 1, tt(0));
        let weights = probes
            .iter()
            .map(|pixel| {
                neutral_reference_coverage(
                    mode,
                    [pixel[0], pixel[1], pixel[2]],
                    tolerance,
                    softness,
                    false,
                )
            })
            .collect::<Vec<_>>();
        let expected = mix_with_weights(&probes, &grained_pixels, &weights);
        let actual = run_plain(&effect, &probes, 12, 1, tt(0));
        assert_eq!(
            actual,
            expected,
            "mode {} must implement its disclosed projection on the probe set",
            mode.key()
        );
        let compiled = plain_compiled(&effect, tt(0));
        if mode == GrainColorMatchMode::Off {
            assert_eq!(
                compiled.graph().nodes.len(),
                2,
                "off omits the whole matte branch"
            );
            assert_eq!(
                actual, grained_pixels,
                "off leaves the Stage-B output exact"
            );
            assert_eq!(
                compiled.signature_hash(),
                plain_compiled(&strip_stage_c(&effect), tt(0)).signature_hash(),
                "off + amount 100 is the Stage-B graph"
            );
        } else {
            assert!(
                compiled.graph().nodes.iter().any(|node| {
                    matches!(
                        node.kind,
                        EffectGraphNodeKind::UnaryEffect {
                            op: EffectRenderOp::Qualifier { .. },
                            ..
                        } | EffectGraphNodeKind::DomainEffect {
                            op: EffectRenderOp::Qualifier { .. },
                            ..
                        }
                    )
                }),
                "mode {} emits the existing Qualifier node",
                mode.key()
            );
        }
        assert!(
            actual.iter().any(|pixel| !is_identity_pixel(pixel, &probes[0])),
            "mode {} should have at least one covered and one uncovered probe",
            mode.key()
        );
        outputs.push(actual);
        names.push(mode.key());
    }
    for left in 0..names.len() {
        for right in left + 1..names.len() {
            assert_ne!(
                outputs[left], outputs[right],
                "match modes {} and {} must be pairwise distinct on the probes",
                names[left], names[right]
            );
        }
    }
}

#[test]
fn stage_c_luminance_matching_uses_the_context_working_color_space() {
    // With the neutral-grey reference, pure red has luminance 0.2126 in
    // Linear Rec.709 and 0.2627 in Linear Rec.2020. Tolerance 0.26 therefore
    // matches it only in the Rec.2020 working space.
    let pixels = [[1.0, 0.0, 0.0, 1.0]];
    let effect = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("luminance")),
        ("match_color", color(0.5, 0.5, 0.5)),
        ("match_tolerance", float(0.26)),
        ("match_softness", float(0.0)),
    ]);
    let grained_pixels = grained(&effect, &pixels, 1, 1, tt(0));
    let run_in = |space: WorkingColorSpace| {
        let compiled = compile_clip_effect_graph(std::slice::from_ref(&effect), &[], tt(0), space)
            .expect("compile Stage C in working space");
        apply_compiled_effect_graph_rgba_f32(float_view(&pixels, 1, 1), &compiled, 0)
            .expect("execute Stage C in working space")
            .pixels()
            .to_vec()
    };
    let rec709 = run_in(WorkingColorSpace::LinearRec709);
    let rec2020 = run_in(WorkingColorSpace::LinearRec2020);
    assert_eq!(
        rec709, grained_pixels,
        "Rec.709 luma distance 0.2874 is outside tolerance 0.26"
    );
    assert_eq!(
        rec2020[0][..3],
        pixels[0][..3],
        "Rec.2020 luma distance 0.2373 is inside tolerance 0.26"
    );
    assert_eq!(rec2020[0][3], pixels[0][3]);
    assert_ne!(
        rec709, rec2020,
        "the working-space context must reach the qualifier"
    );
}

// ---------------------------------------------------------------------------
// Combine, blur, layer extraction and projection
// ---------------------------------------------------------------------------

#[test]
fn stage_c_combine_multiply_and_screen_use_both_branch_coverages() {
    let primary = [[1.0, 0.2, 0.3, 1.0], [1.0, 0.8, 0.9, 0.75]];
    // Alpha 0.5 (with arbitrary RGB) gives exact L = 0.5. Red matching at
    // reference 0.5, tolerance 0, softness 1 gives exact C = 0.5 at red 1.0.
    let auxiliary = [[0.2, 0.7, 0.4, 0.5], [0.6, 0.1, 0.9, 0.5]];
    let asset = AssetId::new();
    let combined_effect = |combination: &str| {
        fresh_node(&[
            ("blend_amount", float(100.0)),
            ("matte_combination", menu(combination)),
            ("matte_blur", float(0.0)),
            ("match_mode", menu("red")),
            ("match_color", color(0.5, 0.5, 0.5)),
            ("match_tolerance", float(0.0)),
            ("match_softness", float(1.0)),
            ("match_invert", boolean(false)),
            (
                "matte_source",
                PropertyValue::VisualSource(source(asset, TimelineTime::ZERO)),
            ),
            ("matte_channel", menu("alpha")),
            ("matte_size", menu("center")),
        ])
    };
    let multiply_effect = combined_effect("multiply");
    let screen_effect = combined_effect("screen");
    let grained_pixels = grained(&multiply_effect, &primary, 2, 1, tt(0));
    let multiply = run_prepared(
        &multiply_effect,
        &primary,
        2,
        1,
        Some((&auxiliary, 2, 1)),
        tt(0),
        None,
    );
    let screen = run_prepared(
        &screen_effect,
        &primary,
        2,
        1,
        Some((&auxiliary, 2, 1)),
        tt(0),
        None,
    );
    assert_pixels_close(
        &multiply,
        &mix_with_weights(&primary, &grained_pixels, &[0.25, 0.25]),
        1.0e-6,
    );
    assert_pixels_close(
        &screen,
        &mix_with_weights(&primary, &grained_pixels, &[0.75, 0.75]),
        1.0e-6,
    );
    assert_ne!(
        multiply, screen,
        "Multiply (0.5 * 0.5 = 0.25) and Screen (0.5 + 0.5 * 0.5 = 0.75) differ"
    );
    for index in 0..2 {
        assert_eq!(multiply[index][3], primary[index][3]);
        assert_eq!(screen[index][3], primary[index][3]);
    }
    let multiply_graph = prepare(&multiply_effect, None).evaluate(tt(0)).unwrap();
    let screen_graph = prepare(&screen_effect, None).evaluate(tt(0)).unwrap();
    for (graph, mode) in [
        (&multiply_graph, MaskCombineMode::Multiply),
        (&screen_graph, MaskCombineMode::Screen),
    ] {
        assert!(graph.graph().nodes.iter().any(|node| {
            matches!(
                node.kind,
                EffectGraphNodeKind::MaskCombine { mask_op, .. } if mask_op == mode
            )
        }));
    }
    assert_ne!(
        multiply_graph.signature_hash(),
        screen_graph.signature_hash(),
        "when both branches exist the combine mode changes graph identity"
    );
    // With only one branch the combine menu is unreachable and inert.
    let color_only = |combination: &str| {
        fresh_node(&[
            ("blend_amount", float(100.0)),
            ("matte_combination", menu(combination)),
            ("match_mode", menu("red")),
            ("match_color", color(0.5, 0.5, 0.5)),
            ("match_tolerance", float(0.1)),
            ("match_softness", float(0.0)),
        ])
    };
    assert_eq!(
        plain_compiled(&color_only("multiply"), tt(0)).signature_hash(),
        plain_compiled(&color_only("screen"), tt(0)).signature_hash(),
        "combine is inert with only the colour branch"
    );
    let layer_only = |combination: &str| {
        fresh_node(&[
            ("blend_amount", float(100.0)),
            ("matte_combination", menu(combination)),
            ("match_mode", menu("off")),
            (
                "matte_source",
                PropertyValue::VisualSource(source(asset, TimelineTime::ZERO)),
            ),
            ("matte_channel", menu("alpha")),
        ])
    };
    let layer_multiply = prepare(&layer_only("multiply"), None).evaluate(tt(0)).unwrap();
    let layer_screen = prepare(&layer_only("screen"), None).evaluate(tt(0)).unwrap();
    assert_eq!(
        layer_multiply.signature_hash(),
        layer_screen.signature_hash(),
        "combine is inert with only the layer branch"
    );
}

#[test]
fn stage_c_matte_blur_runs_after_combine_and_on_the_final_alpha_mask() {
    let width = 6u32;
    let primary: [[f32; 4]; 6] = [
        [0.5, 0.2, 0.3, 1.0],
        [0.8, 0.3, 0.4, 1.0],
        [0.8, 0.4, 0.5, 1.0],
        [0.8, 0.5, 0.6, 1.0],
        [0.8, 0.6, 0.7, 1.0],
        [0.8, 0.7, 0.8, 1.0],
    ];
    let auxiliary: [[f32; 4]; 6] = [
        [0.5, 0.5, 0.5, 1.0],
        [0.5, 0.5, 0.5, 0.0],
        [0.5, 0.5, 0.5, 0.0],
        [0.5, 0.5, 0.5, 0.0],
        [0.5, 0.5, 0.5, 0.0],
        [0.5, 0.5, 0.5, 0.0],
    ];
    let asset = AssetId::new();
    let blurred = |radius: f32| {
        fresh_node(&[
            ("blend_amount", float(100.0)),
            ("matte_combination", menu("multiply")),
            ("matte_blur", float(radius)),
            ("match_mode", menu("red")),
            ("match_color", color(0.5, 0.5, 0.5)),
            ("match_tolerance", float(0.1)),
            ("match_softness", float(0.0)),
            (
                "matte_source",
                PropertyValue::VisualSource(source(asset, TimelineTime::ZERO)),
            ),
            ("matte_channel", menu("alpha")),
            ("matte_size", menu("center")),
        ])
    };
    let no_blur_effect = blurred(0.0);
    let blur_effect = blurred(1.0);
    let grained_pixels = grained(&no_blur_effect, &primary, width, 1, tt(0));
    let no_blur = run_prepared(
        &no_blur_effect,
        &primary,
        width,
        1,
        Some((&auxiliary, width, 1)),
        tt(0),
        None,
    );
    assert_pixels_bits(
        &no_blur,
        &mix_with_weights(&primary, &grained_pixels, &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    );
    let blur = run_prepared(
        &blur_effect,
        &primary,
        width,
        1,
        Some((&auxiliary, width, 1)),
        tt(0),
        None,
    );
    assert_ne!(blur, no_blur, "matte blur must change the combined mask");
    assert_ne!(
        blur[1], grained_pixels[1],
        "a combined mask blurred AFTER Multiply spreads into a neighbour where the layer alpha was zero"
    );
    assert_ne!(
        blur[1][..3],
        primary[1][..3],
        "the neighbour receives fractional restore"
    );
    assert_ne!(
        blur[0][..3],
        primary[0][..3],
        "the original full-coverage pixel is softened by the box feather"
    );
    for index in 0..width as usize {
        assert_eq!(
            blur[index][3], primary[index][3],
            "blur touches only alpha masks"
        );
    }

    let no_blur_graph = prepare(&no_blur_effect, None).evaluate(tt(0)).unwrap();
    let blur_graph = prepare(&blur_effect, None).evaluate(tt(0)).unwrap();
    assert!(!no_blur_graph.graph().nodes.iter().any(|node| {
        matches!(
            node.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::BoxBlur { .. }, .. }
                | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::BoxBlur { .. }, .. }
        )
    }));
    let combine_id = blur_graph
        .graph()
        .nodes
        .iter()
        .find_map(|node| {
            matches!(node.kind, EffectGraphNodeKind::MaskCombine { .. }).then_some(node.id)
        })
        .expect("MaskCombine node");
    let (blur_id, blur_input) = blur_graph
        .graph()
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::DomainEffect {
                input, op: EffectRenderOp::BoxBlur { .. }, ..
            } => Some((node.id, *input)),
            _ => None,
        })
        .expect("matte feather BoxBlur node");
    assert_eq!(
        blur_input, combine_id,
        "the feather must consume the combined AlphaMask, not either branch"
    );
    let matte_mix = blur_graph
        .graph()
        .nodes
        .iter()
        .find_map(|node| match node.kind {
            EffectGraphNodeKind::MatteMix { matte, .. } => Some(matte),
            _ => None,
        })
        .expect("MatteMix node");
    assert_eq!(
        matte_mix, blur_id,
        "MatteMix consumes the post-combine blurred mask"
    );
    assert_ne!(
        no_blur_graph.signature_hash(),
        blur_graph.signature_hash(),
        "a positive blur radius changes graph identity"
    );
}

#[test]
fn stage_c_layer_modes_use_premultiplied_intensity_alpha_and_inversions() {
    let primary = [[0.2, 0.4, 0.6, 1.0], [1.2, -0.1, 0.8, 0.75]];
    // Associated RGB at alpha 0.25: [0.2, 0.1, 0.05]. The documented
    // 0.299/0.587/0.114 intensity is 0.1242, NOT straight RGB's 0.4968.
    let auxiliary = [[0.8, 0.4, 0.2, 0.25], [0.8, 0.4, 0.2, 0.25]];
    let asset = AssetId::new();
    let mut outputs = Vec::new();
    let mut weight_sets = Vec::new();
    for channel in FilmGrainMatteChannel::ALL {
        let effect = fresh_node(&[
            ("blend_amount", float(100.0)),
            ("match_mode", menu("off")),
            (
                "matte_source",
                PropertyValue::VisualSource(source(asset, TimelineTime::ZERO)),
            ),
            ("matte_channel", menu(channel.as_key())),
            ("matte_size", menu("center")),
        ]);
        let grained_pixels = grained(&effect, &primary, 2, 1, tt(0));
        let weights = center_layer_weights(2, 1, 2, 1, &auxiliary, channel);
        let actual = run_prepared(
            &effect,
            &primary,
            2,
            1,
            Some((&auxiliary, 2, 1)),
            tt(0),
            None,
        );
        assert_pixels_close(
            &actual,
            &mix_with_weights(&primary, &grained_pixels, &weights),
            1.0e-6,
        );
        for index in 0..2 {
            assert_eq!(actual[index][3], primary[index][3]);
        }
        outputs.push(actual);
        weight_sets.push(weights);
    }
    let intensity = weight_sets[0][0];
    let alpha = weight_sets[1][0];
    let inverted_intensity = weight_sets[2][0];
    let inverted_alpha = weight_sets[3][0];
    assert!(
        (intensity - 0.1242).abs() < 1.0e-6,
        "premultiplied luma {intensity}"
    );
    assert!((alpha - 0.25).abs() < 1.0e-9);
    assert!((inverted_intensity - (1.0 - intensity)).abs() < 1.0e-9);
    assert!((inverted_alpha - 0.75).abs() < 1.0e-9);
    assert!(
        (intensity - 0.4968).abs() > 0.1,
        "intensity is premultiplied, not straight RGB luma"
    );
    for left in 0..outputs.len() {
        for right in left + 1..outputs.len() {
            assert_ne!(
                outputs[left],
                outputs[right],
                "mask modes {} and {} must produce distinct pixels",
                FilmGrainMatteChannel::ALL[left].as_key(),
                FilmGrainMatteChannel::ALL[right].as_key()
            );
        }
    }
}

#[test]
fn stage_c_layer_projection_centers_or_stretches_non_square_masks() {
    // 3x2 mask over 4x4 and 5x3 primaries; alpha checkerboard.
    let auxiliary: [[f32; 4]; 6] = [
        [0.2, 0.3, 0.4, 1.0],
        [0.8, 0.1, 0.2, 0.0],
        [0.1, 0.6, 0.3, 1.0],
        [0.5, 0.2, 0.7, 0.0],
        [0.3, 0.8, 0.4, 1.0],
        [0.6, 0.6, 0.6, 0.0],
    ];
    let asset = AssetId::new();
    let effect = |size: &str, channel: &str| {
        fresh_node(&[
            ("blend_amount", float(100.0)),
            ("match_mode", menu("off")),
            (
                "matte_source",
                PropertyValue::VisualSource(source(asset, TimelineTime::ZERO)),
            ),
            ("matte_channel", menu(channel)),
            ("matte_size", menu(size)),
        ])
    };
    let verify_center = |width: u32, height: u32, expected_center: &[f32]| {
        let primary = grid_pixels(width, height);
        let center_effect = effect("center", "alpha");
        let grained_pixels = grained(&center_effect, &primary, width, height, tt(0));
        let center_weights = center_layer_weights(
            width,
            height,
            3,
            2,
            &auxiliary,
            FilmGrainMatteChannel::Alpha,
        );
        assert_eq!(center_weights.as_slice(), expected_center);
        let center = run_prepared(
            &center_effect,
            &primary,
            width,
            height,
            Some((&auxiliary, 3, 2)),
            tt(0),
            None,
        );
        assert_pixels_bits(
            &center,
            &mix_with_weights(&primary, &grained_pixels, &center_weights),
        );
        for (index, pixel) in center.iter().enumerate() {
            assert_eq!(
                pixel[3], primary[index][3],
                "projection never rewrites primary alpha"
            );
        }

        // Center rounding for primary width 4/mask 3: (4-3+1)/2 = 1, primary
        // 5/mask 3: (5-3+1)/2 = 1 (integer floor); height 4/mask 2: 3/2 = 1,
        // height 3/mask 2: 2/2 = 1. Outside texels are transparent.
        let stretch_effect = effect("stretch", "alpha");
        let stretch_weights = stretch_layer_weights(
            width,
            height,
            3,
            2,
            &auxiliary,
            FilmGrainMatteChannel::Alpha,
        );
        let stretch = run_prepared(
            &stretch_effect,
            &primary,
            width,
            height,
            Some((&auxiliary, 3, 2)),
            tt(0),
            None,
        );
        let stretch_grained = grained(&stretch_effect, &primary, width, height, tt(0));
        assert_pixels_close(
            &stretch,
            &mix_with_weights(&primary, &stretch_grained, &stretch_weights),
            1.0e-6,
        );
        assert_ne!(
            center, stretch,
            "center and stretch must differ for the {width}x{height} primary"
        );
        assert!(
            stretch_weights.iter().any(|weight| *weight > 0.0),
            "stretched projection covers the primary"
        );
    };
    // 4x4 primary: row0/row3 outside; row1 alpha [1,0,1]; row2 [0,1,0].
    verify_center(
        4,
        4,
        &[
            0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
    );
    // 5x3 primary: row0 outside; row1 [0,1,0,1,0]; row2 [0,0,1,0,0].
    verify_center(
        5,
        3,
        &[
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0,
        ],
    );

    // Inverted alpha flips both the mask and the transparent outside: the
    // border (outside coverage 0 -> inverted 1) restores original RGB while an
    // inside alpha-1 texel becomes grained.
    let width = 4u32;
    let height = 4u32;
    let primary = grid_pixels(width, height);
    let inverted_effect = effect("center", "inverted_alpha");
    let inverted_grained = grained(&inverted_effect, &primary, width, height, tt(0));
    let inverted_weights = center_layer_weights(
        width,
        height,
        3,
        2,
        &auxiliary,
        FilmGrainMatteChannel::InvertedAlpha,
    );
    assert_eq!(
        inverted_weights[0], 1.0,
        "outside a centered mask is inverted white"
    );
    // Row 1, column 1 of the 4x4 primary is index 5.
    assert_eq!(inverted_weights[5], 0.0, "alpha 1 texel inverts to black");
    let inverted = run_prepared(
        &inverted_effect,
        &primary,
        width,
        height,
        Some((&auxiliary, 3, 2)),
        tt(0),
        None,
    );
    assert_pixels_bits(
        &inverted,
        &mix_with_weights(&primary, &inverted_grained, &inverted_weights),
    );
    assert_eq!(inverted[0][..3], primary[0][..3]);
    assert_eq!(inverted[5], inverted_grained[5]);
    for (index, pixel) in inverted.iter().enumerate() {
        assert_eq!(pixel[3], primary[index][3]);
    }

    // A fully opaque 3x2 auxiliary stretched over the 4x4 primary covers every
    // pixel including the frame edges; center leaves its outside transparent.
    let opaque: [[f32; 4]; 6] = [[0.4, 0.6, 0.8, 1.0]; 6];
    let stretch_opaque = effect("stretch", "alpha");
    let opaque_primary = grid_pixels(width, height);
    let opaque_grained = grained(&stretch_opaque, &opaque_primary, width, height, tt(0));
    let opaque_actual = run_prepared(
        &stretch_opaque,
        &opaque_primary,
        width,
        height,
        Some((&opaque, 3, 2)),
        tt(0),
        None,
    );
    let stretch_weights =
        stretch_layer_weights(width, height, 3, 2, &opaque, FilmGrainMatteChannel::Alpha);
    assert_pixels_close(
        &opaque_actual,
        &mix_with_weights(&opaque_primary, &opaque_grained, &stretch_weights),
        1.0e-6,
    );
    assert!(
        stretch_weights.iter().all(|weight| *weight > 0.0),
        "bilinear stretch with transparent borders still covers every primary pixel"
    );
    assert!(
        stretch_weights.iter().any(|weight| *weight > 0.99),
        "interior primary pixels are fully covered by an opaque mask"
    );
    let center_opaque_weights =
        center_layer_weights(width, height, 3, 2, &opaque, FilmGrainMatteChannel::Alpha);
    assert_eq!(
        center_opaque_weights[0], 0.0,
        "center border is transparent"
    );
    assert_eq!(center_opaque_weights[5], 1.0, "center inside is opaque");
}

// ---------------------------------------------------------------------------
// Edge safety and hash/identity sensitivity
// ---------------------------------------------------------------------------

#[test]
fn stage_c_one_pixel_hdr_negative_alpha_and_nonfinite_inputs_are_safe() {
    // 1x1 partial matte via softness 0.25 at distance 0.125: t=0.5 -> coverage
    // 0.5; amount 50 -> unit mix 0.25. Exercise alpha 0, fractional alpha and
    // full coverage on one-pixel frames.
    let effect = fresh_node(&[
        ("blend_amount", float(50.0)),
        ("match_mode", menu("red")),
        ("match_color", color(0.5, 0.5, 0.5)),
        ("match_tolerance", float(0.0)),
        ("match_softness", float(0.25)),
    ]);
    for alpha in [0.0_f32, 0.75, 1.0] {
        let original = [[0.625, 0.5, 0.5, alpha]];
        let grained_pixel = grained(&effect, &original, 1, 1, tt(0));
        let actual = run_plain(&effect, &original, 1, 1, tt(0));
        assert_pixels_close(
            &actual,
            &mix_with_weights(&original, &grained_pixel, &[0.25]),
            1.0e-6,
        );
        assert_eq!(actual[0][3], alpha, "1x1 alpha is preserved");
        assert_eq!(grained_pixel[0][3], alpha, "Stage A alpha is preserved");
    }

    // HDR > 1 and negative RGB are not clamped by an active fractional matte.
    let extreme_primary = [[1.4, 0.5, 0.5, 1.0], [-0.5, 0.5, 0.5, 1.0]];
    let half_alpha_aux = [[0.2, 0.3, 0.4, 0.5], [0.2, 0.3, 0.4, 0.5]];
    let asset = AssetId::new();
    let layer_half = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("off")),
        (
            "matte_source",
            PropertyValue::VisualSource(source(asset, TimelineTime::ZERO)),
        ),
        ("matte_channel", menu("alpha")),
        ("matte_size", menu("center")),
    ]);
    let extreme_grained = grained(&layer_half, &extreme_primary, 2, 1, tt(0));
    let extreme = run_prepared(
        &layer_half,
        &extreme_primary,
        2,
        1,
        Some((&half_alpha_aux, 2, 1)),
        tt(0),
        None,
    );
    assert_pixels_close(
        &extreme,
        &mix_with_weights(&extreme_primary, &extreme_grained, &[0.5, 0.5]),
        1.0e-6,
    );
    assert!(extreme[0][0] > 1.0, "HDR stays above 1.0 through MatteMix");
    assert!(
        extreme[1][0] < 0.0,
        "negative RGB stays negative through MatteMix"
    );
    assert_eq!(extreme[0][3], 1.0);
    assert_eq!(extreme[1][3], 1.0);

    // Full layer-white at Amount 100 is the exact original RGBA, including
    // finite HDR/negative/alpha-0 payloads. w==1 copies RGB and never rewrites
    // alpha.
    let edge_primary = [
        [1.4, -0.2, 0.3, 1.0],
        [-0.5, 0.8, 1.2, 0.5],
        [0.9, 0.1, 0.4, 0.0],
        [0.2, 0.3, 0.4, 0.25],
    ];
    let white_aux = [[0.2, 0.3, 0.4, 1.0]; 4];
    let layer_white = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("off")),
        (
            "matte_source",
            PropertyValue::VisualSource(source(asset, TimelineTime::ZERO)),
        ),
        ("matte_channel", menu("alpha")),
        ("matte_size", menu("center")),
    ]);
    let white = run_prepared(
        &layer_white,
        &edge_primary,
        4,
        1,
        Some((&white_aux, 4, 1)),
        tt(0),
        None,
    );
    assert_pixels_bits(&white, &edge_primary);

    // Non-finite safety: the FilmGrain kernel's frozen Stage-A rule leaves a
    // non-finite pixel byte-for-byte untouched, while the public Float32 graph
    // seam refuses such a raster at its typed frame contract before any matte
    // arithmetic can read it (no panic, no NaN coverage propagation).
    let nonfinite_primary = [[f32::NAN, 0.5, 0.5, 1.0], [0.5, f32::INFINITY, 0.2, 0.5]];
    let mut kernel_frame = nonfinite_primary;
    film_grain_frame_f32(&mut kernel_frame, 2, 1, &FilmGrainGrade::default())
        .expect("kernel handles non-finite pixels");
    for (before, after) in nonfinite_primary.iter().zip(&kernel_frame) {
        for channel in 0..4 {
            assert_eq!(
                before[channel].to_bits(),
                after[channel].to_bits(),
                "Stage-A kernel leaves non-finite samples untouched"
            );
        }
    }
    let active_graph = plain_compiled(&fresh_node(&[("blend_amount", float(100.0))]), tt(0));
    let mut session = EffectExecutionSession::default();
    let error = session.apply_compiled_rgba_f32_with_auxiliary(
        float_view(&nonfinite_primary, 2, 1),
        &active_graph,
        0,
        &[],
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(
        matches!(
            error,
            Err(EffectFloatExecutionError::FrameContract(
                EffectFloatFrameError::InvalidSample { index: 0, .. }
            ))
        ),
        "non-finite primary input must be refused by the typed frame contract: {error:?}"
    );
}

#[test]
fn stage_c_active_controls_change_identity_while_inert_ones_do_not() {
    let active = fresh_node(&[("blend_amount", float(100.0))]);
    let active_sig = plain_compiled(&active, tt(0)).signature_hash();
    let stage_b_sig = plain_compiled(&strip_stage_c(&fresh_node(&[])), tt(0)).signature_hash();
    assert_ne!(
        active_sig, stage_b_sig,
        "Amount activates the default RGB matte branch"
    );

    // The remaining colour-key controls all change the graph when the branch is
    // active. Every real match mode has its own identity.
    for (parameter, value) in [
        ("matte_blur", float(2.0)),
        ("match_color", color(0.4, 0.6, 0.7)),
        ("match_tolerance", float(0.2)),
        ("match_softness", float(0.2)),
        ("match_invert", boolean(true)),
    ] {
        let changed = fresh_node(&[("blend_amount", float(100.0)), (parameter, value)]);
        assert_ne!(
            plain_compiled(&changed, tt(0)).signature_hash(),
            active_sig,
            "active {parameter} must change graph identity"
        );
    }
    let mut mode_signatures = std::collections::BTreeSet::new();
    for mode in GrainColorMatchMode::ALL {
        let effect = fresh_node(&[
            ("blend_amount", float(100.0)),
            ("match_mode", menu(mode.key())),
        ]);
        let signature = plain_compiled(&effect, tt(0)).signature_hash();
        assert!(
            mode_signatures.insert(signature),
            "match_mode {} must have a distinct graph identity",
            mode.key()
        );
    }
    let amount_half = fresh_node(&[("blend_amount", float(50.0))]);
    let amount_full = fresh_node(&[("blend_amount", float(100.0))]);
    assert_ne!(
        plain_compiled(&amount_half, tt(0)).signature_hash(),
        active_sig,
        "MatteMix.amount is part of graph identity"
    );
    assert_ne!(
        plain_compiled(&amount_half, tt(0)).signature_hash(),
        plain_compiled(&amount_full, tt(0)).signature_hash()
    );

    // Layer-only active graphs: all four mask modes and both projections have
    // distinct identities via SetMatte's hashed grade/sampling.
    let asset = AssetId::new();
    let bound = |extra: &[(&str, PropertyValue)]| {
        let mut params = vec![
            ("blend_amount", float(100.0)),
            ("match_mode", menu("off")),
            (
                "matte_source",
                PropertyValue::VisualSource(source(asset, TimelineTime::ZERO)),
            ),
        ];
        params.extend_from_slice(extra);
        fresh_node(&params)
    };
    let mut channel_signatures = std::collections::BTreeSet::new();
    for channel in FilmGrainMatteChannel::ALL {
        let effect = bound(&[("matte_channel", menu(channel.as_key()))]);
        let graph = prepare(&effect, None).evaluate(tt(0)).unwrap();
        assert!(
            channel_signatures.insert(graph.signature_hash()),
            "matte_channel {} must change graph identity",
            channel.as_key()
        );
    }
    let center = bound(&[
        ("matte_channel", menu("alpha")),
        ("matte_size", menu("center")),
    ]);
    let stretch = bound(&[
        ("matte_channel", menu("alpha")),
        ("matte_size", menu("stretch")),
    ]);
    assert_ne!(
        prepare(&center, None).evaluate(tt(0)).unwrap().signature_hash(),
        prepare(&stretch, None).evaluate(tt(0)).unwrap().signature_hash(),
        "matte_size center/stretch changes SetMatte grade and sampling identity"
    );

    // Both-branch graphs: Multiply vs Screen changes MaskCombine.mask_op.
    let both = |combination: &str| {
        bound(&[
            ("matte_combination", menu(combination)),
            ("match_mode", menu("red")),
        ])
    };
    assert_ne!(
        prepare(&both("multiply"), None).evaluate(tt(0)).unwrap().signature_hash(),
        prepare(&both("screen"), None).evaluate(tt(0)).unwrap().signature_hash(),
        "matte_combination changes identity only when both branches exist"
    );

    // matte_source selection is host-bound and intentionally outside the pixel
    // graph's semantic identity; the compiled auxiliary binding carries it.
    // Retiming, in contrast, changes ExternalInput.time_offset in the graph.
    let other_asset = AssetId::new();
    let asset_a = bound(&[("matte_channel", menu("alpha"))]);
    let asset_b = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("off")),
        (
            "matte_source",
            PropertyValue::VisualSource(source(other_asset, TimelineTime::ZERO)),
        ),
        ("matte_channel", menu("alpha")),
    ]);
    let graph_a = prepare(&asset_a, None).evaluate(tt(0)).unwrap();
    let graph_b = prepare(&asset_b, None).evaluate(tt(0)).unwrap();
    assert_eq!(
        graph_a.signature_hash(),
        graph_b.signature_hash(),
        "auxiliary source address is bound outside the pixel graph identity"
    );
    assert_eq!(
        graph_a.auxiliary_source_binding(0).unwrap().reference(),
        source(asset, TimelineTime::ZERO)
    );
    assert_eq!(
        graph_b.auxiliary_source_binding(0).unwrap().reference(),
        source(other_asset, TimelineTime::ZERO)
    );
    let retimed = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("off")),
        (
            "matte_source",
            PropertyValue::VisualSource(source(asset, tt(1))),
        ),
        ("matte_channel", menu("alpha")),
    ]);
    let retimed_graph = prepare(&retimed, None).evaluate(tt(0)).unwrap();
    assert_ne!(
        retimed_graph.signature_hash(),
        graph_a.signature_hash(),
        "retiming the mask source changes the ExternalInput time_offset identity"
    );
    assert_eq!(
        retimed_graph.auxiliary_source_binding(0).unwrap().reference(),
        source(asset, tt(1))
    );

    // Inert controls at Amount 0: none of the other ten controls changes the
    // Stage-B default graph, even if their stored values would be active.
    for (parameter, value) in [
        ("matte_combination", menu("screen")),
        ("matte_blur", float(50.0)),
        ("match_mode", menu("hue")),
        ("match_color", color(0.1, 0.2, 0.3)),
        ("match_tolerance", float(0.9)),
        ("match_softness", float(0.9)),
        ("match_invert", boolean(true)),
        (
            "matte_source",
            PropertyValue::VisualSource(source(asset, tt(1))),
        ),
        ("matte_channel", menu("inverted_alpha")),
        ("matte_size", menu("stretch")),
    ] {
        let inert = fresh_node(&[("blend_amount", float(0.0)), (parameter, value)]);
        assert_eq!(
            plain_compiled(&inert, tt(0)).signature_hash(),
            stage_b_sig,
            "amount 0 must keep {parameter} inert in graph identity"
        );
    }
}

// ---------------------------------------------------------------------------
// Per-instance temporal contract and host auxiliary seams
// ---------------------------------------------------------------------------

#[test]
fn stage_c_retimed_mask_declares_finite_temporal_extent_and_handles_animated_amount() {
    let asset = AssetId::new();
    let offset = tt(1);
    let expected_extent = EffectTemporalInputExtent {
        past: EffectTemporalSpan::None,
        future: EffectTemporalSpan::Finite(offset),
    };
    let negative_offset = TimelineTime::new(-1, 25).expect("negative one frame");
    let expected_negative = EffectTemporalInputExtent {
        past: EffectTemporalSpan::Finite(tt(1)),
        future: EffectTemporalSpan::None,
    };
    let retimed = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("off")),
        (
            "matte_source",
            PropertyValue::VisualSource(source(asset, offset)),
        ),
        ("matte_channel", menu("alpha")),
        ("matte_size", menu("center")),
    ]);
    assert_eq!(
        crate::film_grain::author_time_extent(&retimed),
        expected_extent
    );
    let negative = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("off")),
        (
            "matte_source",
            PropertyValue::VisualSource(source(asset, negative_offset)),
        ),
        ("matte_channel", menu("alpha")),
    ]);
    assert_eq!(
        crate::film_grain::author_time_extent(&negative),
        expected_negative
    );

    let background = [[0.5, 0.3, 0.2, 1.0], [0.4, 0.6, 0.8, 0.5]];
    let aux_zero = [[0.2, 0.3, 0.4, 0.0], [0.2, 0.3, 0.4, 0.0]];
    let aux_one = [[0.2, 0.3, 0.4, 1.0], [0.2, 0.3, 0.4, 1.0]];
    let context = frame_context();
    let program = prepare(&retimed, Some(context));
    let at_zero = program.evaluate(TimelineTime::ZERO).expect("evaluate retimed mask at 0");
    let at_one = program.evaluate(tt(1)).expect("evaluate retimed mask at frame 1");
    for graph in [&at_zero, &at_one] {
        let stage = &graph.stage_bindings()[0];
        assert_eq!(stage.contract().topology, EffectGraphTopology::GeneralDag);
        assert_eq!(
            stage.contract().execution_modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        );
        assert_eq!(
            stage.contract().temporal_input,
            expected_extent,
            "the finite retime extent is declared on the Stage C contract"
        );
        assert!(!stage.primary_history_is_explicit());
        assert_eq!(
            graph.primary_temporal_input_extent().expect("primary extent"),
            EffectTemporalInputExtent::CURRENT_FRAME,
            "an auxiliary retime must not become primary history"
        );
        assert!(!graph.requires_primary_temporal_execution());
        assert_eq!(graph.auxiliary_inputs().len(), 1);
        assert_eq!(
            graph.auxiliary_source_binding(0).expect("aux binding").reference(),
            source(asset, offset)
        );
        let external_offset = graph.graph().nodes.iter().find_map(|node| match node.kind {
            EffectGraphNodeKind::ExternalInput { time_offset, .. } => Some(time_offset),
            _ => None,
        });
        assert_eq!(external_offset, Some(offset));
    }
    let grained_zero = grained(&retimed, &background, 2, 1, TimelineTime::ZERO);
    assert_eq!(
        run_compiled(&at_zero, &background, 2, 1, Some((&aux_zero, 2, 1))),
        grained_zero,
        "transparent mask at primary frame 0 leaves the Stage-B grain exact"
    );
    assert_pixels_bits(
        &run_compiled(&at_one, &background, 2, 1, Some((&aux_one, 2, 1))),
        &background,
    );

    // Static zero Amount never consumes the retimed layer and keeps current-frame.
    let static_zero = fresh_node(&[
        ("blend_amount", float(0.0)),
        ("match_mode", menu("off")),
        (
            "matte_source",
            PropertyValue::VisualSource(source(asset, offset)),
        ),
        ("matte_channel", menu("alpha")),
    ]);
    assert_eq!(
        crate::film_grain::author_time_extent(&static_zero),
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    let zero_graph = prepare(&static_zero, Some(frame_context()))
        .evaluate(tt(1))
        .expect("static zero evaluates at a later frame");
    assert_eq!(
        zero_graph.stage_bindings()[0].contract().temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(
        zero_graph.stage_bindings()[0].contract().topology,
        EffectGraphTopology::GeneralDag
    );
    assert!(zero_graph.auxiliary_inputs().is_empty());

    // A positive Amount with an unbound mask, or with an un-retimed bound mask,
    // stays current-frame.
    let unbound = fresh_node(&[("blend_amount", float(100.0)), ("match_mode", menu("off"))]);
    assert_eq!(
        crate::film_grain::author_time_extent(&unbound),
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    let unretimed = fresh_node(&[
        ("blend_amount", float(100.0)),
        ("match_mode", menu("off")),
        (
            "matte_source",
            PropertyValue::VisualSource(source(asset, TimelineTime::ZERO)),
        ),
        ("matte_channel", menu("alpha")),
    ]);
    assert_eq!(
        crate::film_grain::author_time_extent(&unretimed),
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    let unretimed_graph = prepare(&unretimed, Some(frame_context()))
        .evaluate(tt(1))
        .expect("un-retimed bound mask evaluates");
    assert_eq!(
        unretimed_graph.stage_bindings()[0].contract().temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );

    // Animated Amount: zero at frame 0 and 100 at frame 1. The per-instance
    // contract declares the finite retime even though the first sample emits
    // no matte nodes; the second sample builds the DAG and consumes the layer.
    let mut animated = fresh_node(&[
        ("match_mode", menu("off")),
        (
            "matte_source",
            PropertyValue::VisualSource(source(asset, offset)),
        ),
        ("matte_channel", menu("alpha")),
    ]);
    let amount_path = path("blend_amount");
    for (time, value) in [(TimelineTime::ZERO, 0.0), (tt(1), 100.0)] {
        animated
            .properties
            .set_keyframe(
                &amount_path,
                Keyframe::linear(time, PropertyValue::Float(value)),
            )
            .expect("animate blend_amount");
    }
    assert!(animated.properties.property(&amount_path).expect("blend_amount").is_animated());
    assert_eq!(
        crate::film_grain::author_time_extent(&animated),
        expected_extent
    );
    let animated_program = prepare(&animated, Some(frame_context()));
    let animated_zero =
        animated_program.evaluate(TimelineTime::ZERO).expect("animated amount at 0");
    let animated_one = animated_program.evaluate(tt(1)).expect("animated amount at 1");
    assert_eq!(
        animated_zero.stage_bindings()[0].contract().temporal_input,
        expected_extent,
        "even the matte-free sample keeps the declared finite retime contract"
    );
    assert!(animated_zero.auxiliary_inputs().is_empty());
    assert_eq!(animated_one.auxiliary_inputs().len(), 1);
    assert_eq!(
        animated_one.stage_bindings()[0].contract().temporal_input,
        expected_extent
    );
    assert_pixels_bits(
        &run_compiled(&animated_one, &background, 2, 1, Some((&aux_one, 2, 1))),
        &background,
    );
}

#[test]
fn stage_c_auxiliary_sources_switch_preview_fallbacks_badge_and_strict_programs_refuse() {
    let primary = [[0.5, 0.3, 0.2, 1.0], [0.4, 0.6, 0.8, 0.5]];
    let asset_a = AssetId::new();
    let asset_b = AssetId::new();
    let effect_for = |asset: AssetId| {
        fresh_node(&[
            ("blend_amount", float(100.0)),
            ("match_mode", menu("off")),
            (
                "matte_source",
                PropertyValue::VisualSource(source(asset, TimelineTime::ZERO)),
            ),
            ("matte_channel", menu("alpha")),
            ("matte_size", menu("center")),
        ])
    };
    let effect_a = effect_for(asset_a);
    let effect_b = effect_for(asset_b);
    let graph_a = prepare(&effect_a, None).evaluate(tt(0)).unwrap();
    let graph_b = prepare(&effect_b, None).evaluate(tt(0)).unwrap();
    assert_eq!(
        graph_a.auxiliary_source_binding(0).unwrap().reference(),
        source(asset_a, TimelineTime::ZERO)
    );
    assert_eq!(
        graph_b.auxiliary_source_binding(0).unwrap().reference(),
        source(asset_b, TimelineTime::ZERO)
    );
    assert_eq!(
        graph_a.signature_hash(),
        graph_b.signature_hash(),
        "source selection is host binding identity, not a pixel-op identity"
    );

    // Real Float32 rasters through the prepared-program / execution-session
    // seam: source A receives transparent alpha and stays Stage-B; source B
    // receives opaque alpha and restores the original RGB exactly.
    let transparent_aux = [[0.2, 0.3, 0.4, 0.0], [0.2, 0.3, 0.4, 0.0]];
    let opaque_aux = [[0.2, 0.3, 0.4, 1.0], [0.2, 0.3, 0.4, 1.0]];
    let stage_b = grained(&effect_a, &primary, 2, 1, tt(0));
    assert_eq!(
        run_compiled(&graph_a, &primary, 2, 1, Some((&transparent_aux, 2, 1))),
        stage_b
    );
    assert_pixels_bits(
        &run_compiled(&graph_b, &primary, 2, 1, Some((&opaque_aux, 2, 1))),
        &primary,
    );

    // Unbound mask is a deliberate no-op branch: no auxiliary slot, no Preview
    // badge and Stage-B pixels.
    let unbound = fresh_node(&[("blend_amount", float(100.0)), ("match_mode", menu("off"))]);
    let unbound_preview = PreparedEffectProgram::prepare_for_auxiliary_preview(
        std::slice::from_ref(&unbound),
        &[],
        WS,
    )
    .expect("prepare unbound preview");
    let unbound_graph = unbound_preview.evaluate(tt(0)).expect("unbound preview graph");
    assert!(unbound_graph.auxiliary_inputs().is_empty());
    assert_eq!(unbound_graph.auxiliary_preview_fallbacks().count(), 0);
    assert_eq!(
        run_compiled(&unbound_graph, &primary, 2, 1, None),
        grained(&unbound, &primary, 2, 1, tt(0))
    );

    // Missing/unavailable bound source: Preview preparation yields the
    // existing typed fallback badge and an identity stage; Export/strict
    // programs refuse the Preview-only API and execution without the raster.
    let strict = prepare(&effect_a, None);
    assert!(!strict.auxiliary_preview_enabled());
    assert!(
        strict
            .evaluate_auxiliary_preview(tt(0), &[source(asset_a, TimelineTime::ZERO)])
            .is_err(),
        "strict Export programs refuse Preview fallback"
    );
    let preview = PreparedEffectProgram::prepare_for_auxiliary_preview(
        std::slice::from_ref(&effect_a),
        &[],
        WS,
    )
    .expect("prepare auxiliary preview");
    assert!(preview.auxiliary_preview_enabled());
    let fallback_graph = preview
        .evaluate_auxiliary_preview(tt(0), &[source(asset_a, TimelineTime::ZERO)])
        .expect("unavailable source preview graph");
    assert!(fallback_graph.auxiliary_inputs().is_empty());
    let fallbacks = fallback_graph.auxiliary_preview_fallbacks().collect::<Vec<_>>();
    assert_eq!(fallbacks.len(), 1);
    assert_eq!(fallbacks[0].effect_id(), effect_a.id);
    assert_eq!(fallbacks[0].parameter_id(), &id("matte_source"));
    assert_eq!(
        fallbacks[0].cause(),
        AuxiliaryPreviewFallbackCause::Unavailable
    );
    assert_eq!(
        run_compiled(&fallback_graph, &primary, 2, 1, None),
        primary,
        "Preview fallback leaves the unfailed identity input untouched"
    );
    let available = preview.evaluate(tt(0)).expect("available source preview");
    assert_eq!(available.auxiliary_inputs().len(), 1);
    assert_eq!(available.auxiliary_preview_fallbacks().count(), 0);

    // Strict execution without the required Float32 binding fails closed.
    let mut session = EffectExecutionSession::default();
    let error = session.apply_compiled_rgba_f32_with_auxiliary(
        float_view(&primary, 2, 1),
        &graph_a,
        0,
        &[],
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(
        error.is_err(),
        "missing auxiliary raster must fail strict execution"
    );
}

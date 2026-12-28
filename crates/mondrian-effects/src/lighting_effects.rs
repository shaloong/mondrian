//! Scene-linear relighting with a shared actual-grid bump map.

mod grade;
mod lighting;

pub use grade::{BumpChannel, LightingError, LightingGrade, LightingParameters};
pub use lighting::{LightParameters, LightType, SurfaceParameters};

use self::lighting::MapGrid;
use crate::{
    materialize_finite_coverage_controlled, sample_auxiliary_f32, AuxiliaryCoordinateMapping,
    AuxiliaryFilter, AuxiliaryFloatFrame, AuxiliaryOutOfBounds, AuxiliarySampling,
    EffectAlphaConsumer, EffectColorDomain, EffectFloatExecutionError, EffectFloatFrame,
    EffectFloatFrameError, EffectFloatFrameView, EffectFrameExtent, EffectProcessorControl,
    EffectRasterBounds, EffectValueFormat, EffectWorkingPrecision,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling};

pub struct LightingBumpGrid {
    pub policy: AuxiliarySampling,
    pub transform: [f32; 6],
}

fn step(sampling: ImageSampling) -> [f32; 2] {
    let par = sampling.sample_aspect_ratio().to_f64() as f32;
    let scales = sampling.render_scale().map(|value| value.to_f64() as f32);
    [par / scales[0], scales[1].recip()]
}

fn raster_origin(bounds: EffectRasterBounds) -> [f32; 2] {
    bounds.origin_half_pixels().map(|value| 0.5 * value as f32)
}

fn lighting_grid(
    source: EffectFrameExtent,
    origin: [f32; 2],
    channel: usize,
    bump: LightingBumpGrid,
) -> MapGrid {
    let [sx, sy] = [source.width().max(1) as f32, source.height().max(1) as f32];
    let [a, b, tx, c, d, ty] = if bump.policy.mapping == AuxiliaryCoordinateMapping::FrameTransform
    {
        bump.transform
    } else {
        [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
    };
    let [a, b, c, d] = [a / sx, b / sy, c / sx, d / sy];
    let [x, y] = origin;
    MapGrid {
        stage_to_map: [a, b, (a * x + b * y) + tx, c, d, (c * x + d * y) + ty],
        channel: channel as u32,
        repeat_edges: bump.policy.out_of_bounds == AuxiliaryOutOfBounds::Clamp,
        nearest: bump.policy.filter == AuxiliaryFilter::Nearest,
    }
}

/// Resolve lighting and material uniforms for the actual layer geometry.
pub fn lighting_effects_gpu_controls(
    grade: LightingGrade,
    source: EffectFrameExtent,
    stage: EffectRasterBounds,
    sampling: ImageSampling,
    bump: Option<LightingBumpGrid>,
) -> [[u32; 4]; 26] {
    let step = step(sampling);
    let origin = raster_origin(stage);
    let size = [
        source.width() as f32 * step[0],
        source.height() as f32 * step[1],
    ];
    let map = bump.map(|bump| lighting_grid(source, origin, grade.bump_channel(), bump));
    grade.evaluate(size).gpu_controls(step, origin, map)
}

fn straight_format() -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    )
}

/// Shade a Float32 image with an optional independent bump map.
pub fn lighting_effects_frame_f32(
    input: EffectFloatFrameView<'_>,
    bump: Option<AuxiliaryFloatFrame<'_>>,
    grade: LightingGrade,
) -> Result<EffectFloatFrame, EffectFloatFrameError> {
    let expected = straight_format();
    if input.format() != expected {
        return Err(EffectFloatFrameError::FormatMismatch { expected, actual: input.format() });
    }
    input.validate()?;
    let extent = input.extent();
    let bump = if grade.uses_bump() {
        if let Some(bump) = bump {
            bump.frame.validate()?;
        }
        bump.map(|frame| (frame, AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP))
    } else {
        None
    };
    let pixels = render_lighting(
        input,
        extent,
        EffectRasterBounds::from_extent(extent),
        bump,
        grade,
        &mut || Ok::<_, EffectFloatFrameError>(()),
    )?;
    EffectFloatFrame::from_pixels(extent, input.format(), input.sampling(), pixels)
}

pub(crate) fn apply_lighting_effects_controlled(
    input: EffectFloatFrame,
    source: EffectFrameExtent,
    bump: Option<(AuxiliaryFloatFrame<'_>, AuxiliarySampling)>,
    grade: LightingGrade,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    if input.is_empty() || grade.is_identity() {
        return Ok(input);
    }
    let mut checkpoint = || {
        control
            .checkpoint()
            .map_err(|reason| EffectFloatExecutionError::Stopped { reason })
    };
    let mut input = materialize_finite_coverage_controlled(
        input,
        EffectAlphaConsumer::StraightCoverageOperation,
        &mut checkpoint,
    )?;
    let bounds = EffectRasterBounds::centered_on(source, input.extent())
        .ok_or(EffectFloatFrameError::ExtentOverflow)?;
    *input.allocation_mut() =
        render_lighting(input.view(), source, bounds, bump, grade, &mut checkpoint)?;
    input.set_format_after_write(input.format().with_alpha(ColorFrameAlpha::StraightCoverage));
    input.view().validate_controlled(&mut checkpoint)?;
    Ok(input)
}

pub(crate) fn render_lighting<E: From<EffectFloatFrameError>>(
    input: EffectFloatFrameView<'_>,
    source: EffectFrameExtent,
    bounds: EffectRasterBounds,
    bump: Option<(AuxiliaryFloatFrame<'_>, AuxiliarySampling)>,
    grade: LightingGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let actual = input.extent();
    let [width, height] = [actual.width() as usize, actual.height() as usize];
    let pixels = width.checked_mul(height).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    if pixels != input.pixels().len() {
        return Err(EffectFloatFrameError::ExtentMismatch {
            expected: pixels,
            actual: input.pixels().len(),
        }
        .into());
    }
    let bytes = pixels.checked_mul(16).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(pixels)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes: bytes })?;
    if actual.is_empty() {
        return Ok(output);
    }
    let step = step(input.sampling());
    let origin = raster_origin(bounds);
    let size = [
        source.width() as f32 * step[0],
        source.height() as f32 * step[1],
    ];
    let lighting = grade.evaluate(size);
    let bump = bump.filter(|_| lighting.requires_bump()).map(|(bump, mut policy)| {
        let grid = lighting_grid(
            source,
            origin,
            grade.bump_channel(),
            LightingBumpGrid { policy, transform: bump.transform },
        );
        policy.mapping = AuxiliaryCoordinateMapping::PrimaryGrid;
        (bump, policy, grid.stage_to_map)
    });
    for (index, &original) in input.pixels().iter().enumerate() {
        if index.is_multiple_of(128) {
            checkpoint()?;
        }
        if original[3] <= 0.0 {
            output.push(original);
            continue;
        }
        let center = [(index % width) as f32 + 0.5, (index / width) as f32 + 0.5];
        let point = std::array::from_fn(|axis| (center[axis] + origin[axis]) * step[axis]);
        let normal = bump.map_or([0.0, 0.0, 1.0], |(frame, policy, transform)| {
            let [a, b, tx, c, d, ty] = transform;
            let height = |dx, dy| {
                let [x, y] = [center[0] + dx, center[1] + dy];
                let uv = [(a * x + b * y) + tx, (c * x + d * y) + ty];
                sample_auxiliary_f32(frame, uv, policy)[grade.bump_channel()].clamp(0.0, 1.0)
            };
            lighting.normal(
                [height(-1.0, 0.0), height(1.0, 0.0)],
                [height(0.0, -1.0), height(0.0, 1.0)],
                step,
            )
        });
        output.push(lighting.shade(original, point, normal));
    }
    Ok(output)
}

#[cfg(test)]
mod graph_tests {
    use super::*;
    use crate::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        EffectGpuSpatialPass, EffectGpuStage, EffectType, PreparedEffectProgram,
    };
    use mondrian_core::{
        AssetId, ClipId, PropertyValue, SequenceId, TimelineTime, VisualSourceReference,
        VisualSourceRetime, WorkingColorSpace,
    };

    #[test]
    fn lighting_effects_graph_binds_three_typed_sources_only_for_active_bump() {
        let kind = EffectType::LightingEffects;
        let retime = VisualSourceRetime {
            time_offset: TimelineTime::new(-1, 4).unwrap(),
            ..Default::default()
        };
        let asset = VisualSourceReference::Asset { asset_id: AssetId::new(), retime };
        let clip = VisualSourceReference::Clip { clip_id: ClipId::new(), retime };
        let sequence = VisualSourceReference::Sequence { sequence_id: SequenceId::new(), retime };
        for (reference, enabled, depth) in [
            (asset, false, 33.0),
            (asset, true, 0.0),
            (asset, true, 33.0),
            (clip, true, 33.0),
            (sequence, true, -33.0),
            (VisualSourceReference::Unbound, true, 33.0),
        ] {
            let mut effect = instantiate_effect_node(kind.clone()).unwrap();
            assert_eq!(effect.properties.iter().count(), 53);
            for (name, value) in [
                ("bump_layer", PropertyValue::VisualSource(reference)),
                ("bump_height", PropertyValue::Float(depth)),
                ("light_1_enabled", PropertyValue::Bool(enabled)),
            ] {
                effect
                    .set_static_value_by_parameter(&kind.parameter_id(name).unwrap(), value)
                    .unwrap();
            }
            let graph = compile_clip_effect_graph(
                &[effect],
                &[],
                TimelineTime::ZERO,
                WorkingColorSpace::LinearRec709,
            )
            .unwrap();
            let plan = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            let slot = if enabled && depth != 0.0 && reference != VisualSourceReference::Unbound {
                let [input] = graph.auxiliary_inputs() else {
                    panic!("expected one bump map")
                };
                assert_eq!(input.role(), crate::AuxiliaryRole::Map);
                assert_eq!(
                    graph.auxiliary_source_binding(0).unwrap().reference(),
                    reference
                );
                Some(0)
            } else {
                assert!(graph.auxiliary_inputs().is_empty());
                None
            };
            if enabled {
                assert!(plan.requires_image_sampling());
                assert!(matches!(plan.stages(), [EffectGpuStage::Spatial {
                    pass: EffectGpuSpatialPass::LightingEffects { external_slot, .. }, ..
                }] if *external_slot == slot));
            } else {
                assert!(plan.stages().is_empty());
            }
        }
    }

    #[test]
    fn lighting_effects_graph_requires_bump_in_strict_execution_and_reports_preview_fallback() {
        let kind = EffectType::LightingEffects;
        let parameter = kind.parameter_id("bump_layer").unwrap();
        let light = kind.parameter_id("light_1_enabled").unwrap();
        let depth = kind.parameter_id("bump_height").unwrap();
        let reference = VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: Default::default(),
        };
        let mut effect = instantiate_effect_node(kind).unwrap();
        for (id, value) in [
            (&parameter, PropertyValue::VisualSource(reference)),
            (&light, PropertyValue::Bool(true)),
            (&depth, PropertyValue::Float(30.0)),
        ] {
            effect.set_static_value_by_parameter(id, value).unwrap();
        }
        let time = TimelineTime::ZERO;
        let space = WorkingColorSpace::LinearRec709;
        let strict =
            compile_clip_effect_graph(std::slice::from_ref(&effect), &[], time, space).unwrap();
        let pixels = [[0.4, 0.5, 0.6, 0.7]];
        let raster = EffectFloatFrameView::new(
            EffectFrameExtent::new(1, 1),
            straight_format(),
            ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        assert!(matches!(
            crate::apply_compiled_effect_graph_rgba_f32(raster, &strict, 0),
            Err(EffectFloatExecutionError::AuxiliaryInput(
                crate::EffectExecutionError::AuxiliaryFrameMissing { slot: 0 }
            ))
        ));
        let preview = PreparedEffectProgram::prepare_for_auxiliary_preview(
            std::slice::from_ref(&effect),
            &[],
            space,
        )
        .unwrap()
        .evaluate_auxiliary_preview(time, &[reference])
        .unwrap();
        let fallback = preview.auxiliary_preview_fallbacks().next().unwrap();
        assert_eq!(fallback.effect_id(), effect.id);
        assert_eq!(fallback.parameter_id(), &parameter);
        assert_eq!(fallback.reference(), reference);
        assert_eq!(
            crate::apply_compiled_effect_graph_rgba_f32(raster, &preview, 0)
                .unwrap()
                .pixels(),
            pixels
        );
    }
}

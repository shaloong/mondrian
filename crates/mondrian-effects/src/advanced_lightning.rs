//! Extent-preserving procedural Advanced Lightning for scene-linear Float32.

mod field;
mod grade;
mod obstacle;
mod packet;
mod path;

pub use grade::{AdvancedLightningError, AdvancedLightningGrade, AdvancedLightningParameters};
pub use packet::{LightningGpuControls, LightningGpuGeometry};
pub use path::{Fractal, Mode};

use self::obstacle::ObstacleGrid;
use crate::{
    materialize_finite_coverage_controlled, EffectAlphaConsumer, EffectFloatExecutionError,
    EffectFloatFrame, EffectFloatFrameError, EffectFloatFrameView, EffectFrameExtent,
    EffectProcessorControl, EffectRasterBounds,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling};

pub const LIGHTNING_CPU_GEOMETRY_BYTES: usize = 512 * 1024;
pub const LIGHTNING_GPU_STATIC_BYTES: u64 = 96 * 1024;
pub const LIGHTNING_GPU_OBSTACLE_BYTES: u64 = 5 * 1024 * 1024 / 4;

fn physical_step(sampling: ImageSampling) -> [f32; 2] {
    let ratio = sampling.sample_aspect_ratio().to_f64() as f32;
    let scale = sampling.render_scale().map(|fraction| fraction.to_f64() as f32);
    [ratio / scale[0], scale[1].recip()]
}

/// Prepare the GPU lightning inputs for the current raster and physical sampling.
pub fn lightning_gpu_controls(
    grade: AdvancedLightningGrade,
    source: EffectFrameExtent,
    stage: EffectRasterBounds,
    sampling: ImageSampling,
) -> LightningGpuControls {
    let extent = stage.extent();
    LightningGpuControls::new(
        grade,
        ObstacleGrid {
            extent: [extent.width(), extent.height()],
            physical_step: physical_step(sampling),
            stage_origin: stage.origin_half_pixels().map(|axis| 0.5 * axis as f32),
        },
        [source.width(), source.height()],
    )
}

pub(crate) fn apply_advanced_lightning_controlled(
    frame: EffectFloatFrame,
    source_extent: EffectFrameExtent,
    grade: AdvancedLightningGrade,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    if frame.is_empty() || grade.is_identity() {
        return Ok(frame);
    }
    let mut checkpoint = || {
        control
            .checkpoint()
            .map_err(|reason| EffectFloatExecutionError::Stopped { reason })
    };
    let mut frame = materialize_finite_coverage_controlled(
        frame,
        EffectAlphaConsumer::StraightCoverageOperation,
        &mut checkpoint,
    )?;
    let stage = EffectRasterBounds::centered_on(source_extent, frame.extent())
        .ok_or(EffectFloatFrameError::ExtentOverflow)?;
    *frame.allocation_mut() =
        lightning_pixels(frame.view(), source_extent, stage, grade, &mut checkpoint)?;
    frame.set_format_after_write(frame.format().with_alpha(ColorFrameAlpha::StraightCoverage));
    frame.view().validate_controlled(&mut checkpoint)?;
    Ok(frame)
}

/// Render one Float32 lightning frame against the source alpha obstacle field.
pub fn advanced_lightning_frame_f32(
    primary: EffectFloatFrameView<'_>,
    grade: AdvancedLightningGrade,
) -> Result<EffectFloatFrame, EffectFloatFrameError> {
    let expected = crate::EffectValueFormat::new(
        crate::EffectWorkingPrecision::Float32,
        crate::EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    if primary.format() != expected {
        return Err(EffectFloatFrameError::FormatMismatch { expected, actual: primary.format() });
    }
    primary.validate()?;
    let extent = primary.extent();
    let pixels = lightning_pixels(
        primary,
        extent,
        EffectRasterBounds::from_extent(extent),
        grade,
        &mut || Ok::<_, EffectFloatFrameError>(()),
    )?;
    EffectFloatFrame::from_pixels(extent, expected, primary.sampling(), pixels)
}

pub(crate) fn lightning_pixels<E: From<EffectFloatFrameError>>(
    frame: EffectFloatFrameView<'_>,
    source_extent: EffectFrameExtent,
    stage: EffectRasterBounds,
    grade: AdvancedLightningGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let extent = frame.extent();
    let mut output = Vec::new();
    let length = frame.pixels().len();
    let required_bytes = length.checked_mul(16).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    output
        .try_reserve_exact(length)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes })?;
    if extent.is_empty() {
        return Ok(output);
    }
    if !grade.has_emission() {
        for pixels in frame.pixels().chunks(4096) {
            checkpoint()?;
            if grade.is_identity() {
                output.extend_from_slice(pixels);
            } else {
                output.resize(output.len() + pixels.len(), [0.0; 4]);
            }
        }
        return Ok(output);
    }
    checkpoint()?;
    let grid = ObstacleGrid {
        extent: [extent.width(), extent.height()],
        physical_step: physical_step(frame.sampling()),
        stage_origin: stage.origin_half_pixels().map(|axis| 0.5 * axis as f32),
    };
    let width = extent.width() as usize;
    let field = grade.field(
        grid,
        [source_extent.width(), source_extent.height()],
        |[x, y]| frame.pixels()[y as usize * width + x as usize][3],
    );
    let light = grade.light_profile();
    let half_width = 0.5 * grid.physical_step[0].max(grid.physical_step[1]);
    for (index, &sample) in frame.pixels().iter().enumerate() {
        if index.is_multiple_of(64) {
            checkpoint()?;
        }
        let texel = [(index % width) as u32, (index / width) as u32];
        output.push(field.sample(grid.physical_position(texel), half_width, light, sample));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph, instantiate_effect_node,
        lower_effect_graph_to_gpu_pipeline, EffectColorDomain, EffectGpuSpatialPass,
        EffectGpuStage, EffectType, EffectValueFormat, EffectWorkingPrecision,
    };
    use mondrian_core::{PropertyValue, TimelineTime, WorkingColorSpace};

    #[test]
    fn advanced_lightning_graph_uses_authored_conductivity_and_coverage() {
        let kind = EffectType::AdvancedLightning;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(effect.properties.iter().count(), 24);
        for (key, value) in [
            ("glow_radius", PropertyValue::Float(5.0)),
            ("mode", PropertyValue::Enum("strike".into())),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        let compile = |effect| {
            compile_clip_effect_graph(
                &[effect],
                &[],
                TimelineTime::ZERO,
                WorkingColorSpace::LinearRec709,
            )
            .unwrap()
        };
        let graph = compile(effect.clone());
        assert!(graph.auxiliary_inputs().is_empty());
        assert!(matches!(
            lower_effect_graph_to_gpu_pipeline(&graph).unwrap().stages(),
            [EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::AdvancedLightning { .. },
                ..
            }]
        ));

        let extent = EffectFrameExtent::new(61, 37);
        let empty = vec![[0.0; 4]; 61 * 37];
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let input = EffectFloatFrameView::new(extent, format, ImageSampling::UNIT_SQUARE, &empty);
        let before = apply_compiled_effect_graph_rgba_f32(input, &graph, 0).unwrap();
        let next_frame = apply_compiled_effect_graph_rgba_f32(input, &graph, 1).unwrap();
        assert_eq!(before.pixels(), next_frame.pixels());
        assert!(before.pixels().iter().any(|pixel| pixel[3] > 0.5));
        assert!(before.pixels().iter().any(|pixel| pixel[3] == 0.0));
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id("conductivity_state").unwrap(),
                PropertyValue::Int(14),
            )
            .unwrap();
        let changed = apply_compiled_effect_graph_rgba_f32(input, &compile(effect), 0).unwrap();
        assert_ne!(changed.pixels(), before.pixels());
    }
}

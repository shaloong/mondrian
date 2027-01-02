//! Physically sampled, extent-preserving film damage in scene-linear Float32.

mod model;

pub use model::{
    Dirt, FilmDamage, FilmDamageControls, FilmDamageError, FilmWear, Parameters, Scratch, Vignette,
    MAX_FIBERS,
};

use crate::{
    materialize_finite_coverage_controlled, EffectAlphaConsumer, EffectColorDomain,
    EffectFloatExecutionError, EffectFloatFrame, EffectFloatFrameError, EffectFloatFrameView,
    EffectFrameExtent, EffectProcessorControl, EffectRasterBounds, EffectValueFormat,
    EffectWorkingPrecision,
};
use model::Raster;
use mondrian_core::{ColorFrameAlpha, ImageSampling};

fn raster(source: EffectFrameExtent, stage: EffectRasterBounds, sampling: ImageSampling) -> Raster {
    let par = sampling.sample_aspect_ratio().to_f64() as f32;
    let [sx, sy] = sampling.render_scale().map(|ratio| ratio.to_f64() as f32);
    let physical_step = [par / sx, sy.recip()];
    Raster {
        reference_size: [
            source.width() as f32 * physical_step[0],
            source.height() as f32 * physical_step[1],
        ],
        physical_step,
        origin: stage.origin_half_pixels().map(|axis| 0.5 * axis as f32),
    }
}

/// Prepare the film defect and optical blur uniforms for the current grid.
pub fn film_damage_gpu_controls(
    grade: FilmDamage,
    source: EffectFrameExtent,
    stage: EffectRasterBounds,
    sampling: ImageSampling,
) -> Result<FilmDamageControls, FilmDamageError> {
    grade.gpu_controls(raster(source, stage, sampling))
}

/// Render the frozen film damage grade on one Float32 image.
pub fn film_damage_frame_f32(
    input: EffectFloatFrameView<'_>,
    grade: FilmDamage,
) -> Result<EffectFloatFrame, EffectFloatFrameError> {
    let expected = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    if input.format() != expected {
        return Err(EffectFloatFrameError::FormatMismatch { expected, actual: input.format() });
    }
    input.validate()?;
    let extent = input.extent();
    let pixels = film_damage_pixels(
        input,
        extent,
        EffectRasterBounds::from_extent(extent),
        grade,
        &mut || Ok::<_, EffectFloatFrameError>(()),
    )?;
    EffectFloatFrame::from_pixels(extent, expected, input.sampling(), pixels)
}

pub(crate) fn film_damage_pixels<E: From<EffectFloatFrameError>>(
    input: EffectFloatFrameView<'_>,
    source: EffectFrameExtent,
    stage: EffectRasterBounds,
    grade: FilmDamage,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let extent = input.extent();
    grade.render(
        input.pixels(),
        [extent.width(), extent.height()],
        raster(source, stage, input.sampling()),
        checkpoint,
    )
}

pub(crate) fn apply_film_damage_controlled(
    frame: EffectFloatFrame,
    raster_stage: crate::EffectRasterStage,
    grade: FilmDamage,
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
    let (source, stage) = raster_stage.bind(frame.extent())?;
    *frame.allocation_mut() =
        film_damage_pixels(frame.view(), source, stage, grade, &mut checkpoint)?;
    frame.set_format_after_write(frame.format().with_alpha(ColorFrameAlpha::StraightCoverage));
    frame.view().validate_controlled(&mut checkpoint)?;
    Ok(frame)
}

//! Ordered Clip-local paint strokes and their Float32 execution.

mod author;
mod raster;
pub(crate) use raster::spaced_path;

use std::hash::{Hash, Hasher};

use mondrian_core::{ImageSampling, TimelineTime};

use crate::{
    materialize_finite_coverage_controlled, EffectAlphaConsumer, EffectFloatExecutionError,
    EffectFloatFrame, EffectFloatFrameError, EffectFrameExtent, EffectProcessorControl,
    EffectRasterBounds,
};

pub use author::{
    PaintAuthoringError, PaintBlendMode, PaintOptions, PaintStroke, PaintStrokes, PaintToolKind,
    StrokeDuration,
};
pub(crate) use raster::tiles::{
    tile_scratch_bytes as ordered_tile_scratch_bytes, PaintGrid as OrderedTileGrid,
    PaintTiles as OrderedTiles, StampBounds as TileSupport, TILE_EDGE as ORDERED_TILE_EDGE,
};
use raster::{PaintBlend, PaintGrid, PaintStyle, PaintTool, Stroke, Tip};
pub use raster::{PaintGpuPacket, PaintRasterError};

#[derive(Clone, Debug, PartialEq)]
pub struct PaintFrame {
    strokes: Vec<PaintStroke>,
}

impl PaintFrame {
    /// Freeze the visible strokes at an exact authoring time.
    pub fn at(strokes: &PaintStrokes, time: TimelineTime) -> Self {
        let strokes = strokes
            .visible_at(time)
            .filter(|stroke| stroke.options.flow > 0.0 && stroke.options.opacity > 0.0)
            .cloned()
            .collect();
        Self { strokes }
    }

    /// Whether the frozen stroke set leaves the image unchanged.
    pub fn is_identity(&self) -> bool {
        self.strokes.is_empty()
    }

    /// Estimate raster work from the currently visible strokes.
    pub fn estimated_cost(&self) -> u32 {
        20 + self.strokes.len() as u32 * 4
    }

    pub(crate) fn scratch_bytes(&self, width: u32, height: u32) -> usize {
        if self.is_identity() {
            0
        } else {
            raster::scratch_bytes([width, height])
        }
    }

    /// Prepare the stroke and tile data for the actual GPU raster.
    pub fn gpu_packet(
        &self,
        source: EffectFrameExtent,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
    ) -> Result<PaintGpuPacket, PaintRasterError> {
        self.with_raster_strokes(source, stage, sampling, raster::pack_gpu)
    }

    pub(crate) fn render_cpu<E: From<PaintRasterError>>(
        &self,
        pixels: &[[f32; 4]],
        source: EffectFrameExtent,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<[f32; 4]>, E> {
        self.with_raster_strokes(source, stage, sampling, |grid, strokes| {
            raster::render_controlled(pixels, grid, strokes, checkpoint)
        })
    }

    fn with_raster_strokes<T, E>(
        &self,
        source: EffectFrameExtent,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
        apply: impl FnOnce(PaintGrid, &[Stroke<'_>]) -> Result<T, E>,
    ) -> Result<T, E> {
        let par = sampling.sample_aspect_ratio().to_f64() as f32;
        let rates = sampling.render_scale().map(|value| value.to_f64() as f32);
        let physical_step = [par / rates[0], rates[1].recip()];
        let physical_extent = [
            source.width() as f32 * physical_step[0],
            source.height() as f32 * physical_step[1],
        ];
        let paths: Vec<Vec<_>> = self
            .strokes
            .iter()
            .map(|stroke| {
                stroke
                    .normalized_path
                    .iter()
                    .map(|&[x, y]| [x * physical_extent[0], y * physical_extent[1]])
                    .collect()
            })
            .collect();
        let raster = self
            .strokes
            .iter()
            .zip(&paths)
            .map(|(stroke, path)| Stroke { style: style(stroke.options), path })
            .collect::<Vec<_>>();
        let grid = PaintGrid {
            extent: [stage.extent().width(), stage.extent().height()],
            origin: stage.origin_half_pixels().map(|value| 0.5 * value as f32),
            pixel_step: physical_step,
        };
        apply(grid, &raster)
    }
}

impl Hash for PaintFrame {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.strokes.len().hash(state);
        for stroke in &self.strokes {
            let settings = stroke.options;
            (settings.tool as u8).hash(state);
            (settings.blend as u8).hash(state);
            [
                settings.diameter,
                settings.hardness,
                settings.opacity,
                settings.flow,
                settings.spacing,
                settings.smoothing,
            ]
            .map(f32::to_bits)
            .hash(state);
            settings.clone_offset.map(f32::to_bits).hash(state);
            settings.color.map(f32::to_bits).hash(state);
            stroke.normalized_path.len().hash(state);
            for &point in &stroke.normalized_path {
                point.map(f32::to_bits).hash(state);
            }
        }
    }
}

fn style(settings: PaintOptions) -> PaintStyle {
    let tool = match settings.tool {
        PaintToolKind::Brush => PaintTool::Brush { ink: settings.color },
        PaintToolKind::Clone => PaintTool::Clone { offset: settings.clone_offset },
        PaintToolKind::Eraser => PaintTool::Eraser,
        PaintToolKind::Smudge => PaintTool::Smudge,
    };
    let blend = match settings.blend {
        PaintBlendMode::Normal => PaintBlend::Normal,
        PaintBlendMode::Add => PaintBlend::Add,
        PaintBlendMode::Multiply => PaintBlend::Multiply,
        PaintBlendMode::Screen => PaintBlend::Screen,
    };
    PaintStyle {
        tool,
        tip: Tip {
            diameter: settings.diameter,
            hardness: settings.hardness * 0.01,
            spacing_percent: settings.spacing,
            smoothing: settings.smoothing * 0.01,
        },
        opacity: settings.opacity * 0.01,
        flow: settings.flow * 0.01,
        blend,
    }
}

pub(crate) fn execute_paint_node(
    frame: EffectFloatFrame,
    source: EffectFrameExtent,
    paint: &PaintFrame,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    if frame.is_empty() || paint.is_identity() {
        return Ok(frame);
    }
    let bounds = EffectRasterBounds::centered_on(source, frame.extent())
        .ok_or(EffectFloatFrameError::ExtentOverflow)?;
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
    *frame.allocation_mut() = paint.render_cpu(
        frame.pixels(),
        source,
        bounds,
        frame.sampling(),
        &mut checkpoint,
    )?;
    frame.view().validate_controlled(&mut checkpoint)?;
    Ok(frame)
}

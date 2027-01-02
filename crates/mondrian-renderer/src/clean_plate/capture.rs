use std::io::{self, Read, Seek, SeekFrom, Write};

use mondrian_core::{
    ColorFrameAlpha, ImageSampling, MondrianError, TimelineTime, WorkingColorSpace,
    WorkingRgbaF32Frame,
};
use mondrian_effects::clean_plate::{
    accumulate_clean_plate_band_f32, accumulate_visible_band_f32, reduce_clean_plate_band_f32,
    CleanPlateAlignedFrame, CleanPlateError, CleanPlateReprojection, CleanPlateSampling,
    CLEAN_PLATE_MAX_REFERENCES,
};
use mondrian_effects::{EffectFrameExtent, EffectPixelRoi, EffectProcessorControl};
use mondrian_timeline::visual_schedule::AuxiliaryClipAdmissionError;

use super::PreparedCleanPlateInputs;
use crate::{CpuColorFrame, PreparedClipEffectInputSample};

pub(super) const PIXEL_BYTES: usize = std::mem::size_of::<[f32; 4]>();

/// A single grid established by the actual output of the entering Effect stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanPlateGrid {
    pub extent: EffectFrameExtent,
    pub sampling: ImageSampling,
    pub working_color_space: WorkingColorSpace,
}

/// The render attempt's grant for one entering picture, output and band data.
/// The source resolver separately admits decoder and graph scratch residency.
#[derive(Clone, Copy, Debug)]
pub struct CleanPlateCaptureGrant {
    pub active_bytes: usize,
    pub backing_bytes: u64,
    pub band_input_bytes: usize,
    pub band_pixels: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum CleanPlateCaptureError {
    #[error(transparent)]
    Scope(#[from] AuxiliaryClipAdmissionError),
    #[error(transparent)]
    Program(#[from] MondrianError),
    #[error(transparent)]
    Kernel(#[from] CleanPlateError),
    #[error("Clip reference at {0:?} did not resolve at its exact time")]
    MissingReference(TimelineTime),
    #[error("Clip reference at {time:?} failed: {reason}")]
    Resolve { time: TimelineTime, reason: String },
    #[error("Clip reference at {0:?} has a different working color space")]
    WorkingSpace(TimelineTime),
    #[error("compiled auxiliary slot {0} does not belong to a Clean Plate stage")]
    PlateSlot(u32),
    #[error("the Clean Plate demand belongs to a different prepared visual program")]
    StaleDemand,
    #[error("the authored Clean Plate alignment requires a prepared camera path")]
    TrackingRequired,
    #[error("the Clean Plate camera path belongs to a different Clip input or source revision")]
    StaleTrack,
    #[error(
        "the Clean Plate camera path requires the same raster geometry and working color space"
    )]
    TrackingGrid,
    #[error("Clean Plate tracking requires {required} samples with {granted} available")]
    TrackingBudget { required: i64, granted: usize },
    #[error("the Clean Plate raster size cannot be represented")]
    Size,
    #[error("the Clean Plate active, binding or dispatch grant cannot fit one band row")]
    ActiveBudget,
    #[error("Clean Plate requires {required} backing bytes with {granted} available")]
    BackingBudget { required: u64, granted: u64 },
    #[error("cannot allocate Clean Plate band storage")]
    Allocation(#[from] std::collections::TryReserveError),
    #[error("Clean Plate reference backing I/O failed: {0}")]
    Backing(#[from] io::Error),
    #[error("Clean Plate GPU readback failed: {0}")]
    GpuReadback(String),
    #[error("Clean Plate GPU execution failed: {0}")]
    GpuExecution(String),
}

pub(super) struct CaptureLayout {
    width: u32,
    height: u32,
    rows_per_band: u32,
    pub(super) frame_pixels: usize,
    frame_bytes: u64,
    backing_bytes: u64,
    median: bool,
}

impl CaptureLayout {
    pub(super) fn new(
        extent: EffectFrameExtent,
        references: usize,
        sampling: CleanPlateSampling,
        grant: CleanPlateCaptureGrant,
    ) -> Result<Self, CleanPlateCaptureError> {
        if extent.is_empty() || references == 0 {
            return Err(CleanPlateCaptureError::Size);
        }
        let width = extent.width() as usize;
        let height = extent.height() as usize;
        let frame_pixels = width.checked_mul(height).ok_or(CleanPlateCaptureError::Size)?;
        let frame_bytes =
            frame_pixels.checked_mul(PIXEL_BYTES).ok_or(CleanPlateCaptureError::Size)?;
        let frame_pair_bytes = frame_bytes.checked_mul(2).ok_or(CleanPlateCaptureError::Size)?;
        let median = sampling == CleanPlateSampling::Median && references > 1;
        let planes = if median { references } else { 1 };
        let source_row_bytes =
            (width * PIXEL_BYTES).checked_mul(planes).ok_or(CleanPlateCaptureError::Size)?;
        let active = grant
            .active_bytes
            .checked_sub(frame_pair_bytes)
            .ok_or(CleanPlateCaptureError::ActiveBudget)?;
        let rows = (active / source_row_bytes)
            .min(grant.band_input_bytes / source_row_bytes)
            .min(grant.band_pixels / width)
            .min(height);
        if rows == 0 {
            return Err(CleanPlateCaptureError::ActiveBudget);
        }
        let frame_bytes = u64::try_from(frame_bytes).map_err(|_| CleanPlateCaptureError::Size)?;
        let backing_bytes = if median {
            frame_bytes.checked_mul(references as u64).ok_or(CleanPlateCaptureError::Size)?
        } else {
            0
        };
        if backing_bytes > grant.backing_bytes {
            return Err(CleanPlateCaptureError::BackingBudget {
                required: backing_bytes,
                granted: grant.backing_bytes,
            });
        }
        Ok(Self {
            width: extent.width(),
            height: extent.height(),
            rows_per_band: rows as u32,
            frame_pixels,
            frame_bytes,
            backing_bytes,
            median,
        })
    }

    pub(super) fn bands(
        &self,
    ) -> impl Iterator<Item = (EffectPixelRoi, std::ops::Range<usize>)> + '_ {
        (0..self.height).step_by(self.rows_per_band as usize).map(|row| {
            let rows = (self.height - row).min(self.rows_per_band);
            let start = row as usize * self.width as usize;
            let end = start + rows as usize * self.width as usize;
            (EffectPixelRoi::new(0, row, self.width, rows), start..end)
        })
    }

    pub(super) fn band_pixels(&self) -> usize {
        self.width as usize * self.rows_per_band as usize
    }
}

impl PreparedCleanPlateInputs {
    /// Reserve a single source-grid matte and its maximum geometry/stripe.
    /// Streaming CPU accumulation counts visible samples in a byte plane.
    /// Device counts are charged separately to the device grant.
    pub(super) fn reserve_occlusion(
        &self,
        grid: CleanPlateGrid,
        mut grant: CleanPlateCaptureGrant,
        cpu_counts: bool,
    ) -> Result<CleanPlateCaptureGrant, CleanPlateCaptureError> {
        if let Some(current) = &self.fallback {
            let masks =
                current.clean_plate_occlusion().ok_or(CleanPlateCaptureError::StaleDemand)?;
            let counts = if cpu_counts {
                (grid.extent.width() as usize)
                    .checked_mul(grid.extent.height() as usize)
                    .ok_or(CleanPlateCaptureError::Size)?
            } else {
                0
            };
            grant.active_bytes = grant
                .active_bytes
                .checked_sub(masks.workspace_bytes(grid.extent)?)
                .and_then(|n| n.checked_sub(counts))
                .ok_or(CleanPlateCaptureError::ActiveBudget)?;
        }
        Ok(grant)
    }

    /// Unknown pixels must never become black or transparent holes. Resolve
    /// the exact entering value only if needed and only after all historical
    /// input leases are gone. Never expose missing markers to the compositor.
    pub(super) fn finish_capture(
        &self,
        grid: CleanPlateGrid,
        mut output: Vec<[f32; 4]>,
        mut resolve: impl FnMut(
            &PreparedClipEffectInputSample,
            &mut EffectProcessorControl<'_>,
        ) -> Result<CpuColorFrame, String>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<CpuColorFrame, CleanPlateCaptureError> {
        checkpoint(control)?;
        if let Some(current) = &self.fallback {
            let mut missing = false;
            for band in output.chunks(4096) {
                checkpoint(control)?;
                if band.iter().any(|pixel| pixel[3] < 0.) {
                    missing = true;
                    break;
                }
            }
            if !missing {
                return Ok(working_output(grid, output));
            }
            let time = current.sample().placement().clip_time;
            let frame = resolve(current, control);
            checkpoint(control)?;
            let frame = frame.map_err(|reason| CleanPlateCaptureError::Resolve { time, reason })?;
            if frame.rgba_f32().color_space != grid.working_color_space {
                return Err(CleanPlateCaptureError::WorkingSpace(time));
            }
            let aligned = CleanPlateReprojection::new(grid.extent, grid.sampling, [0.; 2], 0.)?
                .bind_frame_f32(
                    crate::timeline_composite::working_float_view(frame.rgba_f32()),
                    control,
                )?;
            for (band, source) in output.chunks_mut(4096).zip(aligned.source_pixels().chunks(4096))
            {
                checkpoint(control)?;
                for (pixel, current) in band.iter_mut().zip(source) {
                    if pixel[3] < 0. {
                        *pixel = *current;
                    }
                }
            }
        }
        Ok(working_output(grid, output))
    }

    /// Capture each historical reference once and reduce it at the
    /// established actual grid. The caller supplies the existing host prefix
    /// resolver and attempt-owned backing. Average and Maximum require no
    /// backing. The finished frame becomes available only after every band
    /// succeeds, including all replay reads for Median. For tracked foregrounds
    /// the resolver can also be asked for the current entering frame once.
    #[allow(clippy::too_many_arguments)]
    pub fn capture_cpu<B: Read + Write + Seek>(
        &self,
        grid: CleanPlateGrid,
        sampling: CleanPlateSampling,
        edge_extension: f32,
        grant: CleanPlateCaptureGrant,
        open_backing: impl FnOnce(u64) -> io::Result<B>,
        resolve: impl FnMut(
            &PreparedClipEffectInputSample,
            &mut EffectProcessorControl<'_>,
        ) -> Result<CpuColorFrame, String>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<CpuColorFrame, CleanPlateCaptureError> {
        self.capture_with_median(
            grid,
            sampling,
            edge_extension,
            grant,
            open_backing,
            resolve,
            cpu_median,
            control,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn capture_with_median<B: Read + Write + Seek>(
        &self,
        grid: CleanPlateGrid,
        sampling: CleanPlateSampling,
        edge_extension: f32,
        grant: CleanPlateCaptureGrant,
        open_backing: impl FnOnce(u64) -> io::Result<B>,
        mut resolve: impl FnMut(
            &PreparedClipEffectInputSample,
            &mut EffectProcessorControl<'_>,
        ) -> Result<CpuColorFrame, String>,
        mut reduce_median: impl FnMut(
            &[[f32; 4]],
            &mut [[f32; 4]],
            &mut EffectProcessorControl<'_>,
        ) -> Result<(), CleanPlateCaptureError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<CpuColorFrame, CleanPlateCaptureError> {
        checkpoint(control)?;
        let count = self.inputs.len();
        let cpu_counts =
            self.fallback.is_some() && count > 1 && sampling != CleanPlateSampling::Median;
        let grant = self.reserve_occlusion(grid, grant, cpu_counts)?;
        let layout = CaptureLayout::new(grid.extent, count, sampling, grant)?;
        let projections = self.projections(grid, edge_extension)?;
        let mut backing = if layout.median {
            let mut stream = open_backing(layout.backing_bytes)?;
            stream.seek(SeekFrom::Start(0))?;
            Some(stream)
        } else {
            None
        };
        let mut output = blank_pixels(layout.frame_pixels)?;
        let mut counts = Vec::new();
        if cpu_counts {
            counts.try_reserve_exact(layout.frame_pixels)?;
            counts.resize(layout.frame_pixels, 0u8);
        }
        let mut aligned = blank_pixels(layout.band_pixels())?;
        self.visit_sources(
            grid,
            projections,
            &mut resolve,
            |index, _, source, control| {
                for (band, indices) in layout.bands() {
                    let aligned = &mut aligned[..indices.len()];
                    if let Some(source) = source {
                        source.write_band_f32(band, aligned, control)?;
                    } else {
                        checkpoint(control)?;
                        aligned.fill(if self.fallback.is_some() {
                            mondrian_effects::clean_plate::CLEAN_PLATE_MISSING
                        } else {
                            [0.; 4]
                        });
                    }
                    if let Some(backing) = &mut backing {
                        backing.write_all(bytemuck::cast_slice(aligned))?;
                    } else if count == 1 {
                        output[indices].copy_from_slice(aligned);
                    } else if cpu_counts {
                        accumulate_visible_band_f32(
                            aligned,
                            sampling,
                            &mut output[indices.clone()],
                            &mut counts[indices],
                            index + 1 == count,
                            control,
                        )?;
                    } else {
                        accumulate_clean_plate_band_f32(
                            index,
                            count,
                            sampling,
                            aligned,
                            &mut output[indices],
                            control,
                        )?;
                    }
                }
                Ok(())
            },
            control,
        )?;
        drop(aligned);
        if let Some(mut backing) = backing {
            backing.flush()?;
            let mut stack = blank_pixels(layout.band_pixels() * count)?;
            for (_, indices) in layout.bands() {
                let stack = &mut stack[..indices.len() * count];
                let start = (indices.start * PIXEL_BYTES) as u64;
                for (index, band) in stack.chunks_exact_mut(indices.len()).enumerate() {
                    checkpoint(control)?;
                    backing.seek(SeekFrom::Start(start + layout.frame_bytes * index as u64))?;
                    backing.read_exact(bytemuck::cast_slice_mut(band))?;
                }
                reduce_median(stack, &mut output[indices], control)?;
            }
        }
        self.finish_capture(grid, output, resolve, control)
    }

    pub(super) fn projections(
        &self,
        grid: CleanPlateGrid,
        edge_extension: f32,
    ) -> Result<Vec<CleanPlateReprojection>, CleanPlateCaptureError> {
        if self.tracking_grid.is_some_and(|tracking_grid| tracking_grid != grid) {
            return Err(CleanPlateCaptureError::TrackingGrid);
        }
        self.references()
            .map(|(reference, _)| {
                Ok(CleanPlateReprojection::new(
                    grid.extent,
                    grid.sampling,
                    reference.source_offset,
                    edge_extension,
                )?)
            })
            .collect()
    }

    pub(super) fn visit_sources(
        &self,
        grid: CleanPlateGrid,
        projections: Vec<CleanPlateReprojection>,
        mut resolve: impl FnMut(
            &PreparedClipEffectInputSample,
            &mut EffectProcessorControl<'_>,
        ) -> Result<CpuColorFrame, String>,
        mut visit: impl FnMut(
            usize,
            CleanPlateReprojection,
            Option<&CleanPlateAlignedFrame<'_>>,
            &mut EffectProcessorControl<'_>,
        ) -> Result<(), CleanPlateCaptureError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<(), CleanPlateCaptureError> {
        for (index, ((reference, input), projection)) in
            self.references().zip(projections).enumerate()
        {
            checkpoint(control)?;
            if projection.source_roi(grid.extent.full_frame_roi())?.is_none() {
                visit(index, projection, None, control)?;
                continue;
            }
            let occlusion = if let Some(current) = &self.fallback {
                let target =
                    current.clean_plate_occlusion().ok_or(CleanPlateCaptureError::StaleDemand)?;
                let Some(mask) = target.coverage(reference.time, grid.extent, control)? else {
                    visit(index, projection, None, control)?;
                    continue;
                };
                Some(mask)
            } else {
                None
            };
            let source = resolve(input, control);
            checkpoint(control)?;
            let frame = source.map_err(|reason| CleanPlateCaptureError::Resolve {
                time: reference.time,
                reason,
            })?;
            if frame.rgba_f32().color_space != grid.working_color_space {
                return Err(CleanPlateCaptureError::WorkingSpace(reference.time));
            }
            let source = projection
                .bind_frame_f32(
                    crate::timeline_composite::working_float_view(frame.rgba_f32()),
                    control,
                )?
                .with_occlusion(occlusion.as_deref())?;
            visit(index, projection, Some(&source), control)?;
        }
        Ok(())
    }
}

pub(super) fn working_output(grid: CleanPlateGrid, data: Vec<[f32; 4]>) -> CpuColorFrame {
    CpuColorFrame::working(WorkingRgbaF32Frame {
        sampling: grid.sampling,
        alpha: ColorFrameAlpha::StraightCoverage,
        width: grid.extent.width(),
        height: grid.extent.height(),
        data,
        color_space: grid.working_color_space,
    })
}

fn cpu_median(
    stack: &[[f32; 4]],
    output: &mut [[f32; 4]],
    control: &mut EffectProcessorControl<'_>,
) -> Result<(), CleanPlateCaptureError> {
    let count = stack.len() / output.len();
    let mut slices: [&[[f32; 4]]; CLEAN_PLATE_MAX_REFERENCES] = [&[]; CLEAN_PLATE_MAX_REFERENCES];
    for (slice, band) in slices.iter_mut().zip(stack.chunks_exact(output.len())) {
        *slice = band;
    }
    reduce_clean_plate_band_f32(
        &slices[..count],
        CleanPlateSampling::Median,
        output,
        control,
    )?;
    Ok(())
}

pub(super) fn blank_pixels(len: usize) -> Result<Vec<[f32; 4]>, CleanPlateCaptureError> {
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(len)?;
    pixels.resize(len, [0.0; 4]);
    Ok(pixels)
}

pub(super) fn checkpoint(
    control: &mut EffectProcessorControl<'_>,
) -> Result<(), CleanPlateCaptureError> {
    control.checkpoint().map_err(CleanPlateError::Stopped)?;
    Ok(())
}

#[cfg(test)]
#[test]
fn clean_plate_plans_exact_4k_backing_and_device_bands_without_allocating_frames() {
    let extent = EffectFrameExtent::new(4096, 2160);
    let grant = CleanPlateCaptureGrant {
        active_bytes: 512 * 1024 * 1024,
        backing_bytes: 28_311_552_000,
        band_input_bytes: 128 * 1024 * 1024,
        band_pixels: 32 * 65_535,
    };
    let layout = CaptureLayout::new(extent, 200, CleanPlateSampling::Median, grant).unwrap();
    assert_eq!(layout.backing_bytes, 28_311_552_000);
    assert_eq!(layout.bands().count(), 216);
    assert_eq!(layout.band_pixels() * 200 * PIXEL_BYTES, 131_072_000);
    assert_eq!(layout.bands().last().unwrap().1.end, 4096 * 2160);
}

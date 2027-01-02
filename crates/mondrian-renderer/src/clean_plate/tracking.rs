use mondrian_core::mask_data::MaskTrackingSettings;
use mondrian_core::timeline_data::TimelineClipExecutionRef;
use mondrian_core::{
    ColorFrameAlpha, FramePosition, FrameRounding, Rational, TimelineTime, TimelineTimeRange,
};
use mondrian_effects::clean_plate::{CleanPlateError, CleanPlateTrack};
use mondrian_effects::stabilization::{StabilizationAnalyzer, StabilizationError};
use mondrian_effects::tracking::TrackingFrame;
use mondrian_effects::{
    CompiledEffectStageBinding, EffectProcessorControl, EffectStageOrigin,
    EffectTemporalSourceIdentity,
};

use super::{capture::checkpoint, exact_clip_input, CleanPlateCaptureError, CleanPlateGrid};
use crate::prepared_visual_program::PreparedVisualProgramKey;
use crate::{CpuColorFrame, PreparedClipEffectInputSample, PreparedVisualProgram};

/// The host's immutable source evidence and analysis grant for one Clip prefix.
#[derive(Debug, Clone, Copy)]
pub struct CleanPlateTrackingRequest {
    pub grid: CleanPlateGrid,
    pub execution_grid: Rational,
    pub source_identity: EffectTemporalSourceIdentity,
    pub settings: MaskTrackingSettings,
    pub maximum_samples: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TrackScope {
    program: PreparedVisualProgramKey,
    placement: TimelineClipExecutionRef,
    stage: EffectStageOrigin,
    execution_grid: Rational,
    source_identity: EffectTemporalSourceIdentity,
}

impl TrackScope {
    pub(super) fn new(
        program: &PreparedVisualProgram,
        placement: TimelineClipExecutionRef,
        owner_start: TimelineTime,
        stage: &CompiledEffectStageBinding,
        execution_grid: Rational,
        source_identity: EffectTemporalSourceIdentity,
    ) -> Result<Self, CleanPlateCaptureError> {
        Ok(Self {
            program: program.key(),
            placement: TimelineClipExecutionRef { clip_time: owner_start, ..placement },
            stage: program.clip_effect_stage_input(placement, stage)?.origin(),
            execution_grid,
            source_identity,
        })
    }
}

/// Camera analysis created from the same certified Clip prefix used by rendering.
#[derive(Debug)]
pub struct PreparedCleanPlateTrack {
    pub(super) scope: TrackScope,
    pub(super) grid: CleanPlateGrid,
    pub(super) path: CleanPlateTrack,
}

impl PreparedCleanPlateTrack {
    /// Analyze every author-grid sample of the admitted Clip, one raster at a
    /// time. The resolver draws from the frozen source described by the request.
    /// A changed source, prefix or execution grid requires a new analysis.
    pub fn analyze(
        program: &PreparedVisualProgram,
        placement: TimelineClipExecutionRef,
        stage: &CompiledEffectStageBinding,
        request: CleanPlateTrackingRequest,
        mut resolve: impl FnMut(
            &PreparedClipEffectInputSample,
            &mut EffectProcessorControl<'_>,
        ) -> Result<CpuColorFrame, String>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Self, CleanPlateCaptureError> {
        checkpoint(control)?;
        program.schedule().admit_clip_effect_input(placement)?;
        let range = program.schedule().clip_effect_input_author_range(placement)?;
        let scope = TrackScope::new(
            program,
            placement,
            range.start,
            stage,
            request.execution_grid,
            request.source_identity,
        )?;
        let times = tracking_sample_times(
            range,
            program.evaluation_time_base(),
            request.maximum_samples,
        )?;
        let mut analyzer =
            StabilizationAnalyzer::new(request.settings).map_err(CleanPlateError::Tracking)?;
        for time in times {
            checkpoint(control)?;
            let time = time?;
            let input = exact_clip_input(program, placement, stage, request.execution_grid, time)?;
            let source = resolve(&input, control);
            checkpoint(control)?;
            let frame =
                source.map_err(|reason| CleanPlateCaptureError::Resolve { time, reason })?;
            let rgba = frame.rgba_f32();
            if rgba.width != request.grid.extent.width()
                || rgba.height != request.grid.extent.height()
                || rgba.sampling != request.grid.sampling
                || rgba.color_space != request.grid.working_color_space
            {
                return Err(CleanPlateCaptureError::TrackingGrid);
            }
            if !matches!(
                rgba.alpha,
                ColorFrameAlpha::StraightCoverage | ColorFrameAlpha::Opaque
            ) {
                return Err(CleanPlateError::InputAlpha.into());
            }
            let image = TrackingFrame::from_covered_rgba_f32_bounded(
                rgba.width,
                rgba.height,
                &rgba.data,
                request.settings.analysis_max_dimension,
            )
            .map_err(StabilizationError::from)
            .map_err(CleanPlateError::Tracking)?;
            drop(frame);
            let measured =
                analyzer.push_frame(time, image, false, || control.checkpoint().is_err());
            checkpoint(control)?;
            measured.map_err(CleanPlateError::Tracking)?;
        }
        let end = range.end().map_err(CleanPlateError::from)?;
        let analysis = analyzer.finish(end).map_err(CleanPlateError::Tracking)?;
        let path = CleanPlateTrack::new(&analysis, || control.checkpoint().is_err());
        checkpoint(control)?;
        Ok(Self { scope, grid: request.grid, path: path? })
    }
}

pub(super) fn tracking_sample_times(
    range: TimelineTimeRange,
    base: Rational,
    maximum_samples: usize,
) -> Result<impl Iterator<Item = Result<TimelineTime, CleanPlateError>>, CleanPlateCaptureError> {
    let rate = Rational::new(base.den, base.num);
    let count = range
        .duration
        .to_frame_position(rate, FrameRounding::Ceil)
        .map_err(CleanPlateError::from)?
        .frame;
    if count <= 0 {
        return Err(CleanPlateError::EmptyWindow.into());
    }
    if usize::try_from(count).map_or(true, |count| count > maximum_samples) {
        return Err(CleanPlateCaptureError::TrackingBudget {
            required: count,
            granted: maximum_samples,
        });
    }
    Ok((0..count).map(move |ordinal| {
        let offset = TimelineTime::from_frame_position(FramePosition::new(ordinal, base))?;
        range.start.checked_add(offset).map_err(CleanPlateError::from)
    }))
}

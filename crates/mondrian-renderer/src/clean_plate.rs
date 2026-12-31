//! Prepare and capture the source-local references of a Clean Plate occurrence.

use std::io::{self, Read, Seek, Write};

use mondrian_core::mask_data::MaskTrackingSettings;
use mondrian_core::timeline_data::TimelineClipExecutionRef;
use mondrian_core::{Rational, TimelineTimeRange, VisualSourceBoundary, VisualSourceRetime};
use mondrian_effects::clean_plate::{
    clean_plate_reference_times, CleanPlateAlignmentMode, CleanPlateGrade, CleanPlateReference,
    CleanPlateTracking, CleanPlateWindow,
};
use mondrian_effects::{
    CompiledEffectGraph, CompiledEffectStageBinding, EffectProcessorControl,
    EffectTemporalSourceIdentity,
};

use crate::prepared_visual_program::PreparedVisualProgramKey;
use crate::{CpuColorFrame, PreparedClipEffectInputSample, PreparedVisualProgram};

mod capture;
pub use capture::{CleanPlateCaptureError, CleanPlateCaptureGrant, CleanPlateGrid};
mod gpu;
pub use gpu::CleanPlateGpu;
mod tracking;
pub use tracking::{CleanPlateTrackingRequest, PreparedCleanPlateTrack};

#[cfg(test)]
mod tests;

/// A frozen window or a window aligned with the supplied prepared camera path.
pub enum CleanPlateAlignment<'a> {
    Frozen,
    Tracked {
        track: &'a PreparedCleanPlateTrack,
        source_identity: EffectTemporalSourceIdentity,
        policy: CleanPlateTracking,
    },
}

/// Immutable addresses of the values entering one revision-bound Clip stage.
#[derive(Debug)]
pub struct PreparedCleanPlateInputs {
    inputs: Vec<PreparedCleanPlateInput>,
    tracking_grid: Option<CleanPlateGrid>,
    // Only an Object Removal stage with tracked foreground needs an
    // unaligned current picture if every reference is occluded.
    fallback: Option<PreparedClipEffectInputSample>,
}

#[derive(Debug)]
struct PreparedCleanPlateInput {
    reference: CleanPlateReference,
    input: PreparedClipEffectInputSample,
}

/// One reduced plate requested by an exact visual Clip occurrence.
/// Owns the author range and its stage proof without retaining reference pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedCleanPlateDemand {
    program: PreparedVisualProgramKey,
    placement: TimelineClipExecutionRef,
    stage: CompiledEffectStageBinding,
    execution_grid: Rational,
    owner_range: TimelineTimeRange,
    grade: CleanPlateGrade,
}

/// Backend selected by the visual execution route, with its device-only grant.
pub enum CleanPlateReductionBackend<'a> {
    Cpu,
    Gpu {
        executor: &'a CleanPlateGpu,
        workspace_bytes: u64,
    },
}

/// Host-owned evidence and independent resource grants for one window reduction.
pub struct CleanPlateReductionRequest<'a> {
    pub grid: CleanPlateGrid,
    pub source_identity: EffectTemporalSourceIdentity,
    pub tracking_settings: MaskTrackingSettings,
    pub maximum_tracking_samples: usize,
    pub track: Option<&'a PreparedCleanPlateTrack>,
    pub grant: CleanPlateCaptureGrant,
    pub backend: CleanPlateReductionBackend<'a>,
}

impl PreparedCleanPlateDemand {
    pub(crate) fn new(
        program: &PreparedVisualProgram,
        graph: &CompiledEffectGraph,
        placement: TimelineClipExecutionRef,
        execution_grid: Rational,
        slot: u32,
    ) -> Result<Self, CleanPlateCaptureError> {
        let (stage, grade) =
            graph.clean_plate_binding(slot).ok_or(CleanPlateCaptureError::PlateSlot(slot))?;
        program.schedule().admit_clip_effect_input(placement)?;
        program.clip_effect_stage_input(placement, stage)?;
        Ok(Self {
            program: program.key(),
            placement,
            stage: stage.clone(),
            execution_grid,
            owner_range: program.schedule().clip_effect_input_author_range(placement)?,
            grade,
        })
    }

    /// The validated Clip time domain that may be needed for camera analysis.
    pub const fn owner_range(&self) -> TimelineTimeRange {
        self.owner_range
    }

    /// Timeline occurrence whose input samples supply the plate.
    pub const fn placement(&self) -> TimelineClipExecutionRef {
        self.placement
    }

    /// Frozen sampling, alignment and edge controls for this plate request.
    pub const fn grade(&self) -> CleanPlateGrade {
        self.grade
    }

    /// Bind the entering picture at the consumer's exact time for grid admission.
    pub fn current_input(
        &self,
        program: &PreparedVisualProgram,
    ) -> Result<PreparedClipEffectInputSample, CleanPlateCaptureError> {
        self.admit_program(program)?;
        exact_clip_input(
            program,
            self.placement,
            &self.stage,
            self.execution_grid,
            self.placement.clip_time,
        )
    }

    /// Enumerate detached reference roots for source admission before acquiring
    /// pixels. Frozen plates enumerate their exact window. Tracked plates
    /// enumerate the analysis grid, which also covers the later reduction.
    /// The host binds the separate entering raster with `current_input`.
    pub fn reference_input_candidates<'a>(
        &'a self,
        program: &'a PreparedVisualProgram,
        maximum_tracking_samples: usize,
    ) -> Result<
        impl Iterator<Item = Result<PreparedClipEffectInputSample, CleanPlateCaptureError>> + 'a,
        CleanPlateCaptureError,
    > {
        self.admit_program(program)?;
        let (frozen, tracking) = if self.grade.alignment() == CleanPlateAlignmentMode::Frozen {
            (Some(self.prepare_inputs(program, None)?.inputs), None)
        } else {
            let times = tracking::tracking_sample_times(
                self.owner_range,
                program.evaluation_time_base(),
                maximum_tracking_samples,
            )?;
            (None, Some(times))
        };
        Ok(
            frozen.into_iter().flatten().map(|frame| Ok(frame.input)).chain(
                tracking.into_iter().flatten().map(move |time| {
                    exact_clip_input(
                        program,
                        self.placement,
                        &self.stage,
                        self.execution_grid,
                        time?,
                    )
                }),
            ),
        )
    }

    /// Analyze reference motion through the prepared program and caller-owned sample resolver.
    pub fn analyze_track(
        &self,
        program: &PreparedVisualProgram,
        mut request: CleanPlateTrackingRequest,
        resolve: impl FnMut(
            &PreparedClipEffectInputSample,
            &mut EffectProcessorControl<'_>,
        ) -> Result<CpuColorFrame, String>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedCleanPlateTrack, CleanPlateCaptureError> {
        self.admit_program(program)?;
        request.execution_grid = self.execution_grid;
        PreparedCleanPlateTrack::analyze(
            program,
            self.placement,
            &self.stage,
            request,
            resolve,
            control,
        )
    }

    /// Resolve the window after the host has certified source and tracking evidence.
    pub fn prepare_inputs(
        &self,
        program: &PreparedVisualProgram,
        tracking: Option<(&PreparedCleanPlateTrack, EffectTemporalSourceIdentity)>,
    ) -> Result<PreparedCleanPlateInputs, CleanPlateCaptureError> {
        self.admit_program(program)?;
        let tracking_policy = match self.grade.alignment() {
            CleanPlateAlignmentMode::Frozen => None,
            CleanPlateAlignmentMode::Stable => Some(CleanPlateTracking::Stable),
            CleanPlateAlignmentMode::Following => Some(CleanPlateTracking::Following),
        };
        let alignment = if let Some(policy) = tracking_policy {
            let (track, source_identity) =
                tracking.ok_or(CleanPlateCaptureError::TrackingRequired)?;
            CleanPlateAlignment::Tracked { track, source_identity, policy }
        } else {
            CleanPlateAlignment::Frozen
        };
        PreparedCleanPlateInputs::prepare(
            program,
            self.placement,
            &self.stage,
            self.execution_grid,
            self.grade.count(),
            alignment,
        )
    }

    /// Materialize one reduced slot using independently prepared source roots.
    /// Tracking is reused only after checking its complete source/grid scope.
    pub fn reduce<B: Read + Write + Seek>(
        &self,
        program: &PreparedVisualProgram,
        request: CleanPlateReductionRequest<'_>,
        open_backing: impl FnOnce(u64) -> io::Result<B>,
        mut resolve: impl FnMut(
            &PreparedClipEffectInputSample,
            &mut EffectProcessorControl<'_>,
        ) -> Result<CpuColorFrame, String>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<CpuColorFrame, CleanPlateCaptureError> {
        self.admit_program(program)?;
        let analyzed = if request.track.is_none()
            && self.grade.alignment() != CleanPlateAlignmentMode::Frozen
        {
            Some(self.analyze_track(
                program,
                CleanPlateTrackingRequest {
                    grid: request.grid,
                    execution_grid: self.execution_grid,
                    source_identity: request.source_identity,
                    settings: request.tracking_settings,
                    maximum_samples: request.maximum_tracking_samples,
                },
                &mut resolve,
                control,
            )?)
        } else {
            None
        };
        let tracking = request
            .track
            .or(analyzed.as_ref())
            .map(|track| (track, request.source_identity));
        let inputs = self.prepare_inputs(program, tracking)?;
        match request.backend {
            CleanPlateReductionBackend::Cpu => inputs.capture_cpu(
                request.grid,
                self.grade.sampling(),
                self.grade.edge_extension(),
                request.grant,
                open_backing,
                resolve,
                control,
            ),
            CleanPlateReductionBackend::Gpu { executor, workspace_bytes } => executor.capture(
                &inputs,
                request.grid,
                self.grade.sampling(),
                self.grade.edge_extension(),
                request.grant,
                workspace_bytes,
                open_backing,
                resolve,
                control,
            ),
        }
    }

    fn admit_program(&self, program: &PreparedVisualProgram) -> Result<(), CleanPlateCaptureError> {
        if program.key() != self.program {
            return Err(CleanPlateCaptureError::StaleDemand);
        }
        Ok(())
    }
}

impl PreparedCleanPlateInputs {
    /// Bind the exact evaluated KEY-18 stage to its host reference window.
    /// Tracked modes accept only a path for this occurrence and source identity.
    pub fn prepare_for_slot(
        program: &PreparedVisualProgram,
        graph: &CompiledEffectGraph,
        placement: TimelineClipExecutionRef,
        execution_grid: Rational,
        slot: u32,
        tracking: Option<(&PreparedCleanPlateTrack, EffectTemporalSourceIdentity)>,
    ) -> Result<(Self, CleanPlateGrade), CleanPlateCaptureError> {
        let demand =
            PreparedCleanPlateDemand::new(program, graph, placement, execution_grid, slot)?;
        Ok((demand.prepare_inputs(program, tracking)?, demand.grade()))
    }

    /// Select on the prepared Sequence's author grid and resolve each reference
    /// through the owning Clip's exact retime and entering Effect graph. The
    /// execution grid only controls deterministic per-reference Effect seeds.
    pub fn prepare(
        program: &PreparedVisualProgram,
        placement: TimelineClipExecutionRef,
        stage: &CompiledEffectStageBinding,
        execution_grid: Rational,
        count: usize,
        alignment: CleanPlateAlignment<'_>,
    ) -> Result<Self, CleanPlateCaptureError> {
        program.schedule().admit_clip_effect_input(placement)?;
        let range = program.schedule().clip_effect_input_author_range(placement)?;
        let base = program.evaluation_time_base();
        let rate = Rational::new(base.den, base.num);
        let (references, tracking_grid) = match alignment {
            CleanPlateAlignment::Frozen => {
                let references = clean_plate_reference_times(
                    range,
                    range,
                    rate,
                    placement.clip_time,
                    count,
                    CleanPlateWindow::Frozen,
                )?
                .into_iter()
                .map(|time| CleanPlateReference { time, source_offset: [0.0; 2] })
                .collect();
                (references, None)
            }
            CleanPlateAlignment::Tracked { track, source_identity, policy } => {
                let scope = tracking::TrackScope::new(
                    program,
                    placement,
                    range.start,
                    stage,
                    execution_grid,
                    source_identity,
                )?;
                if track.scope != scope {
                    return Err(CleanPlateCaptureError::StaleTrack);
                }
                (
                    track.path.references(range, rate, placement.clip_time, count, policy)?,
                    Some(track.grid),
                )
            }
        };
        let inputs = references
            .into_iter()
            .map(|reference| {
                let input =
                    exact_clip_input(program, placement, stage, execution_grid, reference.time)?;
                Ok(PreparedCleanPlateInput { reference, input })
            })
            .collect::<Result<Vec<_>, CleanPlateCaptureError>>()?;
        let fallback = if inputs.first().is_some_and(|i| i.input.clean_plate_occlusion().is_some())
        {
            Some(exact_clip_input(
                program,
                placement,
                stage,
                execution_grid,
                placement.clip_time,
            )?)
        } else {
            None
        };
        Ok(Self { inputs, tracking_grid, fallback })
    }

    /// Execution consumes these references in fixed author order.
    pub fn references(
        &self,
    ) -> impl ExactSizeIterator<Item = (CleanPlateReference, &PreparedClipEffectInputSample)> {
        self.inputs.iter().map(|sample| (sample.reference, &sample.input))
    }
}

fn exact_clip_input(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    stage: &CompiledEffectStageBinding,
    execution_grid: Rational,
    time: mondrian_core::TimelineTime,
) -> Result<PreparedClipEffectInputSample, CleanPlateCaptureError> {
    let selected = TimelineClipExecutionRef { clip_time: time, ..placement };
    let policy = VisualSourceRetime {
        mode: VisualSourceBoundary::Transparent,
        ..Default::default()
    };
    program
        .prepare_clip_effect_input_sample(selected, stage, policy, execution_grid)?
        .filter(|input| input.sample().placement() == selected)
        .ok_or(CleanPlateCaptureError::MissingReference(time))
}

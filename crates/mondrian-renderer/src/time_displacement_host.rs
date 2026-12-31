//! Schedule sparse stage requests after the map is known. No source decoder,
//! host callback or mutable execution object enters a frozen visual closure.
mod resident;
use crate::{
    prepared_visual_program::PreparedVisualProgramKey, timeline_auxiliary_frame_view,
    CpuColorFrame, PreparedClipEffectInputSample, PreparedVisualAuxiliaryAddress,
    PreparedVisualAuxiliaryKey, PreparedVisualProgram,
};
use mondrian_core::{
    timeline_data::TimelineClipExecutionRef, ColorFrameAlpha, ImageSampling, Rational,
    VisualSourceBoundary, VisualSourceRetime, WorkingColorSpace, WorkingRgbaF32Frame,
};
use mondrian_effects::{
    time_displacement::{DisplacementPlan, DisplacementSample, TimeDisplacementGrade},
    AuxiliaryFloatFrame, AuxiliaryPolicy, AuxiliaryResolution, CompiledEffectGraph,
    CompiledEffectStageBinding, EffectFrameExtent,
};
pub use resident::{displacement_residency, publish_displacement, DisplacementPicture};

/// Exact consumer proof. The separate authored Map retains its own placement,
/// retime and projection. A pre-rendered result cannot stand in for the Map.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PreparedDisplacementDemand {
    program: PreparedVisualProgramKey,
    placement: TimelineClipExecutionRef,
    stage: CompiledEffectStageBinding,
    grid: Rational,
    grade: TimeDisplacementGrade,
    map: PreparedVisualAuxiliaryKey,
}

impl PreparedDisplacementDemand {
    pub(crate) fn new(
        program: &PreparedVisualProgram,
        graph: &CompiledEffectGraph,
        key: PreparedVisualAuxiliaryKey,
        grid: Rational,
    ) -> Result<Self, String> {
        let placement = key.placement.ok_or("time displacement must belong to a Clip")?;
        let (stage, grade, map_slot) =
            graph.time_displacement_binding(key.slot).ok_or("missing displacement stage")?;
        if stage.stage_index() != key.stage_index
            || grade.owner_time() != placement.clip_time
            || map_slot == key.slot
        {
            return Err("displacement stage has the wrong time or placement".into());
        }
        let map = PreparedVisualAuxiliaryKey::for_slot(graph, key.placement, map_slot)
            .filter(|map| {
                map.stage_index == key.stage_index
                    && matches!(map.address, PreparedVisualAuxiliaryAddress::Authored(_))
            })
            .ok_or("displacement map has no authored source in the same stage")?;
        program
            .schedule()
            .admit_clip_effect_input(placement)
            .map_err(|e| e.to_string())?;
        program.clip_effect_stage_input(placement, stage).map_err(|e| e.to_string())?;
        Ok(Self {
            program: program.key(),
            placement,
            stage: stage.clone(),
            grid,
            grade,
            map,
        })
    }

    pub const fn map_key(&self) -> PreparedVisualAuxiliaryKey {
        self.map
    }
    pub const fn placement(&self) -> TimelineClipExecutionRef {
        self.placement
    }

    fn admit(&self, program: &PreparedVisualProgram) -> Result<(), String> {
        if program.key() != self.program {
            return Err("displacement sample belongs to a different source revision".into());
        }
        Ok(())
    }

    /// One entering raster establishes the real effect-stage geometry, even
    /// with upstream bounds changes or materialized non-square pixels.
    pub fn current_input(
        &self,
        program: &PreparedVisualProgram,
    ) -> Result<PreparedClipEffectInputSample, String> {
        self.admit(program)?;
        let retime = VisualSourceRetime {
            mode: VisualSourceBoundary::Transparent,
            ..Default::default()
        };
        program
            .prepare_clip_effect_input_sample(self.placement, &self.stage, retime, self.grid)
            .map_err(|e| e.to_string())?
            .filter(|sample| sample.sample().placement() == self.placement)
            .ok_or_else(|| "missing entering picture for time displacement".to_owned())
    }

    pub fn input(
        &self,
        program: &PreparedVisualProgram,
        sample: &DisplacementSample,
    ) -> Result<PreparedClipEffectInputSample, String> {
        self.admit(program)?;
        program
            .prepare_displacement_sample(self.placement, &self.stage, sample, self.grid)
            .map_err(|e| e.to_string())
    }

    /// The producer has already registered Map and current input in their own
    /// grids. The grant excludes both resident leases and any unrelated roots.
    pub fn freeze(
        &self,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        map: &CpuColorFrame,
        private_bytes: u64,
        cancelled: impl FnMut() -> bool,
    ) -> Result<DisplacementPlan, String> {
        let input = AuxiliaryFloatFrame::new(
            timeline_auxiliary_frame_view(map),
            AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        );
        DisplacementPlan::freeze(
            &self.grade,
            extent,
            sampling,
            input,
            usize::try_from(private_bytes).unwrap_or(usize::MAX),
            cancelled,
        )
        .map_err(|e| e.to_string())
    }

    /// Each invocation receives a single exact prefix input and the number of
    /// live private bytes to keep out of that closure's grant. Every decoded
    /// picture is released after its disjoint index group has been scattered.
    pub fn render_cpu(
        &self,
        program: &PreparedVisualProgram,
        map: &CpuColorFrame,
        space: WorkingColorSpace,
        private_bytes: u64,
        mut cancelled: impl FnMut() -> bool,
        mut render: impl FnMut(&PreparedClipEffectInputSample, u64) -> Result<CpuColorFrame, String>,
    ) -> Result<CpuColorFrame, String> {
        if map.rgba_f32().color_space != space || cancelled() {
            return Err("displacement map stopped or has the wrong working space".into());
        }
        let current = render(&self.current_input(program)?, 0)?;
        let view = timeline_auxiliary_frame_view(&current);
        let extent = view.extent();
        let sampling = view.sampling();
        let current_bytes = u64::try_from(size_of_val(view.pixels())).map_err(|e| e.to_string())?;
        if current.rgba_f32().color_space != space
            || !matches!(
                view.format().alpha(),
                ColorFrameAlpha::StraightCoverage | ColorFrameAlpha::Opaque
            )
        {
            return Err("displacement input has the wrong color or alpha domain".into());
        }
        let active = private_bytes
            .checked_sub(current_bytes)
            .ok_or("displacement input exceeds the host grant")?;
        let plan = self.freeze(extent, sampling, map, active, &mut cancelled)?;
        let mut current = plan
            .samples()
            .iter()
            .any(|sample| sample.time() == self.placement.clip_time)
            .then_some(current);
        let reserved = plan.cpu_working_set_bytes() as u64;
        let grant = if current.is_some() {
            active
        } else {
            private_bytes
        };
        let mut output = plan
            .cpu_accumulator(usize::try_from(grant).unwrap_or(usize::MAX))
            .map_err(|e| e.to_string())?;
        for sample in plan.samples() {
            if cancelled() {
                return Err("time displacement was cancelled".into());
            }
            let frame = if sample.time() == self.placement.clip_time {
                current.take().ok_or("duplicate displacement center")?
            } else {
                let held = if current.is_some() {
                    reserved
                        .checked_add(current_bytes)
                        .ok_or("displacement reservation overflow")?
                } else {
                    reserved
                };
                render(&self.input(program, sample)?, held)?
            };
            if frame.rgba_f32().color_space != space {
                return Err("displacement prefix changed working space".into());
            }
            output
                .push(
                    sample.time(),
                    timeline_auxiliary_frame_view(&frame),
                    &mut cancelled,
                )
                .map_err(|e| e.to_string())?;
        }
        let data = output.finish(cancelled).map_err(|e| e.to_string())?;
        Ok(CpuColorFrame::working(WorkingRgbaF32Frame {
            width: extent.width(),
            height: extent.height(),
            sampling,
            color_space: space,
            alpha: ColorFrameAlpha::StraightCoverage,
            data,
        }))
    }
}

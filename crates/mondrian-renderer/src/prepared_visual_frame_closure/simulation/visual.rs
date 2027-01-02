//! One solver tick addressed to an exact visual consumer. Hosts can provide
//! an evaluator and an immutable pinned range, never a replacement graph.
use super::*;
use crate::{color::WorkingColorModule, CpuColorFrame, RenderCpuColorExecutionSession};
use mondrian_core::ImageSampling;
use mondrian_effects::{EffectFrameExtent, EffectProcessorControl};

pub struct SimulationVisualInput<'a, T> {
    pub(super) owner: &'a PreparedVisualFrameNode<T>,
    pub(super) graph: &'a Arc<CompiledEffectGraph>,
    pub(super) placement: Option<TimelineClipExecutionRef>,
    pub(super) request: SimulationSample,
}

impl<T> SimulationVisualInput<'_, T> {
    pub fn owner(&self) -> &PreparedVisualFrameNode<T> {
        self.owner
    }
    pub fn available_bytes(&self) -> usize {
        self.request.available_bytes
    }
    pub fn reference(&self) -> VisualSourceReference {
        self.request.source.reference
    }

    /// Reuse the same Clip/Sequence admission as current auxiliary inputs.
    /// Stateful child programs cannot run backwards on a live ordered bank.
    pub fn prepare<U>(
        &self,
        range: &PreparedVisualRangeClosure,
        policy: PreparedVisualChildCanvasPolicy,
        evaluate: impl FnMut(
            &Arc<PreparedVisualProgram>,
            PreparedVisualFrameInvocation<'_>,
        ) -> Result<PreparedVisualFrameEvaluation<U>, String>,
    ) -> Result<PreparedSimulationPicture<U>, String> {
        let consumer = SimulationConsumer::new(
            range,
            self.owner,
            self.placement,
            self.graph,
            self.request.source.occurrence,
            policy,
        )
        .map_err(|e| e.to_string())?;
        let picture = consumer.prepare(self.request, evaluate).map_err(|e| e.to_string())?;
        if let PreparedSimulationPicture::Frame { closure, .. } = &picture {
            for node in closure.nodes() {
                if crate::timeline_plan_requires_continuity(node.evaluation().plan()) {
                    return Err("simulation history cannot seek a continuous source".into());
                }
            }
        }
        Ok(picture)
    }

    /// A conversion and registration are sequential. The original and its
    /// replacement may coexist, but only one final image is kept by the host.
    pub fn working_bytes(&self, grid: Resolution, populated: bool) -> Result<usize, String> {
        (grid.width as usize)
            .checked_mul(grid.height as usize)
            .and_then(|n| n.checked_mul(if populated { 32 } else { 16 }))
            .filter(|&n| n > 0 && n <= self.available_bytes())
            .ok_or_else(|| "simulation visual raster exceeds the working-set grant".into())
    }

    /// Validate the exact producer-selected canvas and normalize its alpha
    /// and color through the ordinary Timeline auxiliary registration path.
    pub fn register(
        &self,
        rendered: Option<(CpuColorFrame, mondrian_core::types::ColorEngine)>,
        grid: Resolution,
        sampling: ImageSampling,
        colors: &mut RenderCpuColorExecutionSession,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<CpuColorFrame, String> {
        self.working_bytes(grid, rendered.is_some())?;
        control.check().map_err(|e| e.to_string())?;
        let space = self.owner.color_context().working_color_space();
        let extent = EffectFrameExtent::new(grid.width, grid.height);
        let frame = if let Some((source, engine)) = rendered {
            let view = crate::timeline_auxiliary_frame_view(&source);
            if (view.extent(), view.sampling()) != (extent, sampling) {
                return Err("simulation child changed its admitted image domain".into());
            }
            if source.rgba_f32().color_space != space {
                Some(
                    WorkingColorModule::execute_cpu(&source, space, engine, colors)
                        .map_err(|e| e.to_string())?
                        .into_frame(),
                )
            } else {
                Some(source)
            }
        } else {
            None
        };
        crate::register_timeline_auxiliary_raster(frame.as_ref(), extent, sampling, space, control)
            .map_err(|e| e.to_string())
    }
}

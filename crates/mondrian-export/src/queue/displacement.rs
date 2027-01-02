//! Original-stage temporal scatter. A scheduling map is evaluated once as a
//! working picture. Its result and every exact Clip-prefix sample retain
//! separate CPU / device leases, never a window of resident samples.
use super::*;
use mondrian_renderer::{
    time_displacement_host::PreparedDisplacementDemand, PreparedAuxiliaryVisualSource as Source,
    PreparedVisualAuxiliaryKey as Key, PreparedVisualInstanceStep,
};

mod device;
type Node = PreparedVisualFrameNode<PreparedExportNode>;
pub(super) type ResidentFrames = HashMap<Key, (GpuColorFrameHandle, mondrian_core::ImageSampling)>;
pub(super) type Stage = (
    SequenceId,
    mondrian_core::ClipId,
    mondrian_effects::EffectStageOrigin,
);

pub(super) fn required(node: &Node) -> bool {
    node.auxiliary_visual_sources()
        .iter()
        .any(|(_, source)| matches!(source, Source::TimeDisplacement(_)))
}

/// A map can itself be a nested render. Resolve the complete authored path on
/// the CPU so no GPU readback is needed to discover the sample schedule.
pub(super) fn is_map_subtree(inputs: &ExportNodeInputs<'_>) -> bool {
    let path = inputs.node().instance_path();
    path.iter().enumerate().any(|(i, step)| {
        let PreparedVisualInstanceStep::Auxiliary(map) = step else {
            return false;
        };
        inputs.closure().nodes().iter().any(|candidate| {
            candidate.instance_path()==&path[..i] &&
            candidate.auxiliary_visual_sources().iter().any(|(_,source)|
               matches!(source,Source::TimeDisplacement(demand) if demand.map_key()==*map))
        })
    })
}

fn add(a: u64, b: u64) -> Result<u64, String> {
    a.checked_add(b).ok_or_else(|| "displacement working set overflow".to_owned())
}

fn bytes(frame: &CpuColorFrame) -> Result<u64, String> {
    u64::try_from(size_of_val(frame.rgba_f32().data.as_slice())).map_err(|e| e.to_string())
}

pub(super) fn materialize(
    timeline: &TimelineExportSnapshot,
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    mode: ExportPreparedVisualMode,
    frames: &mut auxiliary::FrozenFrames,
    mut held: u64,
) -> Result<(ResidentFrames, u64), ExportPreparedVisualError> {
    validate_snapshot_media_revisions(timeline)?;
    let mut resident = ResidentFrames::new();
    let mut parents = 0;
    for output in inputs.retained_outputs() {
        if let PreparedExportVisualOutput::NestedCpu(frame) = output {
            parents = add(parents, bytes(frame)?)?;
        }
    }
    let node = inputs.node();
    for &(key, ref source) in node.auxiliary_visual_sources() {
        let Source::TimeDisplacement(demand) = source else {
            continue;
        };
        let map = auxiliary::with_cpu_reservation(context, add(parents, held)?, |context| {
            Ok(auxiliary::displacement_map(
                inputs,
                demand.map_key(),
                context,
            )?)
        })?;
        held = add(held, bytes(&map)?)?;
        let current = demand.current_input(node.program())?;
        let placement = demand.placement();
        let stage = (placement.sequence_id, placement.clip_id, current.origin());
        let stack = &mut context.visual_session.displacement_stack;
        if stack.contains(&stage)
            || stack.len() >= mondrian_timeline::sequence::MAX_NESTED_SEQUENCE_RENDER_DEPTH
        {
            return Err("Export displacement re-entered its source stage".to_owned().into());
        }
        let reserve = add(parents, held)?;
        stack.push(stage);
        let gathered = auxiliary::with_cpu_reservation(context, reserve, |context| {
            let granted = context
                .visual_session
                .composite_scratch
                .cpu_working_set_diagnostics()
                .grant
                .max_active_bytes
                .min(context.visual_session.resource_policy.effect_working_bytes as u64);
            let render = Render {
                timeline,
                node,
                demand,
                map: &map,
                private_bytes: granted,
            };
            match mode {
                ExportPreparedVisualMode::Cpu => {
                    let frame = render.cpu(context)?;
                    held = add(held, bytes(&frame)?)?;
                    frames.insert(key, Arc::new(frame));
                }
                ExportPreparedVisualMode::Gpu => {
                    resident.insert(key, device::render(render, context)?);
                }
            }
            Ok(())
        });
        context.visual_session.displacement_stack.pop();
        gathered?;
        frames.insert(demand.map_key(), Arc::new(map));
    }
    validate_snapshot_media_revisions(timeline)?;
    Ok((resident, held))
}

struct Render<'a> {
    timeline: &'a TimelineExportSnapshot,
    node: &'a Node,
    demand: &'a PreparedDisplacementDemand,
    map: &'a CpuColorFrame,
    private_bytes: u64,
}
impl Render<'_> {
    fn cpu(&self, context: &mut ExportFrameRenderContext<'_>) -> Result<CpuColorFrame, String> {
        let cancel = context.cancellation;
        self.demand.render_cpu(
            self.node.program(),
            self.map,
            self.node.color_context().working_color_space(),
            self.private_bytes,
            || cancel.is_canceled(),
            |sample, held| {
                auxiliary::with_cpu_reservation(context, held, |context| {
                    let closure = stage_input::prepare(self.timeline, context, self.node, sample)?;
                    Ok(stage_input::render_cpu(self.timeline, context, &closure)?)
                })
                .map_err(|error| error.to_string())
            },
        )
    }
}

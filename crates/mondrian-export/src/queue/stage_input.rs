//! Detached roots use the frozen owner's exact graph, execution grid, color
//! intent and cancellation. The root output precedes the requesting effect.
use super::*;

pub(super) fn prepare(
    timeline: &TimelineExportSnapshot,
    context: &mut ExportFrameRenderContext<'_>,
    node: &PreparedVisualFrameNode<PreparedExportNode>,
    input: &PreparedClipEffectInputSample,
) -> Result<PreparedExportVisualClosure, String> {
    let sequence = std::iter::once(&timeline.sequence)
        .chain(&timeline.sequences)
        .find(|sequence| {
            sequence.id == node.sequence_id() && sequence.revision == node.sequence_revision()
        })
        .ok_or("stage input owner is missing from the frozen Export snapshot")?;
    let intent = match node.evaluation().execution_request().evaluation().intent {
        mondrian_renderer::TimelineRenderIntent::Export => TimelineVisualExecutionIntent::Export,
        #[cfg(feature = "validation")]
        mondrian_renderer::TimelineRenderIntent::ReferenceOutput => {
            TimelineVisualExecutionIntent::ReferenceOutput
        }
        _ => return Err("unsupported Export stage input intent".into()),
    };
    prepare_export_visual_frame_closure(
        timeline,
        context.visual_session,
        context.cancellation,
        sequence,
        node.position(),
        node.execution_resolution(),
        node.color_context().clone(),
        intent,
        Some(input),
        None,
    )
}

pub(super) fn render_cpu(
    timeline: &TimelineExportSnapshot,
    context: &mut ExportFrameRenderContext<'_>,
    closure: &PreparedExportVisualClosure,
) -> Result<CpuColorFrame, String> {
    let mut result = None;
    execute_export_visual_frame_closure(
        timeline,
        context,
        closure,
        SequenceRenderTarget::Working(&mut result),
    )?;
    result.ok_or_else(|| "Export stage input did not produce a working raster".to_owned())
}

//! Export-owned admission and materialization of reduced Clip input windows.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicU64, Ordering};

use mondrian_renderer::clean_plate::{
    CleanPlateCaptureGrant, CleanPlateGrid, CleanPlateReductionBackend, CleanPlateReductionRequest,
    CleanPlateTrackingRequest, PreparedCleanPlateDemand, PreparedCleanPlateTrack,
};
use mondrian_renderer::{PreparedAuxiliaryVisualSource, PreparedVisualAuxiliaryKey};

use super::*;

type Frames = HashMap<PreparedVisualAuxiliaryKey, Arc<CpuColorFrame>>;
type Stage = (
    SequenceId,
    mondrian_core::ClipId,
    mondrian_effects::EffectStageOrigin,
);

#[derive(Default)]
pub(super) struct Session {
    pub(super) frames: Frames,
    active: Vec<Stage>,
    backing: Arc<AtomicU64>,
    track: Option<(TrackingIdentity, Arc<PreparedCleanPlateTrack>)>,
}

#[derive(PartialEq, Eq)]
struct TrackingIdentity {
    stage: Stage,
    revision: mondrian_core::SequenceRevision,
    endpoint: mondrian_core::timeline_data::TimelineClipEndpointContext,
    time_base: Rational,
    grid: CleanPlateGrid,
    source: EffectTemporalSourceIdentity,
}

/// Reduce the CPU grant while a detached root or its parent runs with other live images.
pub(super) fn with_cpu_reservation<T>(
    context: &mut ExportFrameRenderContext<'_>,
    reserved: u64,
    run: impl FnOnce(&mut ExportFrameRenderContext<'_>) -> Result<T, ExportPreparedVisualError>,
) -> Result<T, ExportPreparedVisualError> {
    let grant = context.visual_session.composite_scratch.cpu_working_set_diagnostics().grant;
    let remaining = grant
        .max_active_bytes
        .checked_sub(reserved)
        .ok_or_else(|| "Export Clean Plate exhausted the CPU working-set grant".to_owned())?;
    context.visual_session.composite_scratch.reconfigure_cpu_working_set(
        mondrian_renderer::TimelineCpuWorkingSetGrant { max_active_bytes: remaining, ..grant },
    );
    let result = run(context);
    context.visual_session.composite_scratch.reconfigure_cpu_working_set(grant);
    result
}

pub(super) fn reduce_node(
    timeline: &TimelineExportSnapshot,
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    mode: ExportPreparedVisualMode,
) -> Result<(Frames, u64), ExportPreparedVisualError> {
    let mut frames = HashMap::new();
    let mut plate_bytes = 0;
    let (mut resident_cpu, mut resident_gpu) = (0u64, 0u64);
    for output in inputs.retained_outputs() {
        let (bytes, total) = match output {
            PreparedExportVisualOutput::NestedCpu(frame) => (
                frame_bytes(frame.rgba_f32().width, frame.rgba_f32().height)?,
                &mut resident_cpu,
            ),
            PreparedExportVisualOutput::NestedGpu(frame)
            | PreparedExportVisualOutput::EffectInputGpu(frame, _) => {
                let descriptor = frame.descriptor();
                (
                    frame_bytes(descriptor.width, descriptor.height)?,
                    &mut resident_gpu,
                )
            }
            PreparedExportVisualOutput::Root => continue,
        };
        *total = checked_add(*total, bytes)?;
    }
    validate_snapshot_media_revisions(timeline)?;
    let source = source_identity(timeline, &context.visual_session.prepared_visual)?;
    for (key, binding) in inputs.node().auxiliary_visual_sources() {
        let PreparedAuxiliaryVisualSource::CleanPlate(demand) = binding else {
            continue;
        };
        let current = demand.current_input(inputs.node().program()).map_err(|e| e.to_string())?;
        let owner = demand.placement();
        let stage = (owner.sequence_id, owner.clip_id, current.origin());
        let reserved = checked_add(resident_cpu, plate_bytes)?;
        let stack = &mut context.visual_session.clean_plate.active;
        if stack.contains(&stage)
            || stack.len() >= mondrian_timeline::sequence::MAX_NESTED_SEQUENCE_RENDER_DEPTH
        {
            return Err(
                "Export Clean Plate reference re-entered an active stage or exceeded nesting depth"
                    .to_owned()
                    .into(),
            );
        }
        stack.push(stage);
        let reduced = with_cpu_reservation(context, reserved, |context| {
            reduce_one(
                timeline,
                context,
                inputs.node(),
                demand,
                &current,
                stage,
                source,
                mode,
                resident_gpu,
            )
        });
        context.visual_session.clean_plate.active.pop();
        let frame = reduced?;
        plate_bytes = checked_add(
            plate_bytes,
            frame_bytes(frame.rgba_f32().width, frame.rgba_f32().height)?,
        )?;
        frames.insert(*key, Arc::new(frame));
    }
    validate_snapshot_media_revisions(timeline)?;
    Ok((frames, plate_bytes))
}

#[allow(clippy::too_many_arguments)]
fn reduce_one(
    timeline: &TimelineExportSnapshot,
    context: &mut ExportFrameRenderContext<'_>,
    node: &mondrian_renderer::PreparedVisualFrameNode<Vec<PreparedExportHeterogeneousElement>>,
    demand: &PreparedCleanPlateDemand,
    current: &PreparedClipEffectInputSample,
    stage: Stage,
    source: EffectTemporalSourceIdentity,
    mode: ExportPreparedVisualMode,
    resident_gpu: u64,
) -> Result<CpuColorFrame, ExportPreparedVisualError> {
    let sequence = std::iter::once(&timeline.sequence)
        .chain(&timeline.sequences)
        .find(|sequence| {
            sequence.id == node.sequence_id() && sequence.revision == node.sequence_revision()
        })
        .ok_or_else(|| "Clean Plate owner is missing from the frozen Export snapshot".to_owned())?;
    let intent = match node.evaluation().execution_request().evaluation().intent {
        mondrian_renderer::TimelineRenderIntent::Export => TimelineVisualExecutionIntent::Export,
        #[cfg(feature = "validation")]
        mondrian_renderer::TimelineRenderIntent::ReferenceOutput => {
            TimelineVisualExecutionIntent::ReferenceOutput
        }
        _ => return Err("Clean Plate received an unsupported Export intent".to_owned().into()),
    };
    let prepare = |context: &mut ExportFrameRenderContext<'_>,
                   input: &PreparedClipEffectInputSample| {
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
    };
    let current_closure = prepare(context, current)?;
    let reference_bytes = current_closure
        .conservative_cpu_materialization_active_bytes()
        .map_err(|error| error.to_string())?;
    let picture = render_reference(timeline, context, &current_closure)?;
    drop(current_closure);
    let current_frame = picture.rgba_f32();
    let grid = CleanPlateGrid {
        extent: EffectFrameExtent::new(current_frame.width, current_frame.height),
        sampling: current_frame.sampling,
        working_color_space: current_frame.color_space,
    };
    let pixels_bytes = frame_bytes(current_frame.width, current_frame.height)?;
    drop(picture);
    let policy = context.visual_session.resource_policy;
    let cpu_bytes = context
        .visual_session
        .composite_scratch
        .cpu_working_set_diagnostics()
        .grant
        .max_active_bytes;
    // The detached source closure charges its own entering picture. The reducer
    // separately holds the result and band buffers while that closure runs.
    let active = cpu_bytes
        .saturating_sub(reference_bytes)
        .saturating_add(pixels_bytes)
        .min(policy.effect_working_bytes as u64);
    let reserve = active.saturating_sub(pixels_bytes);
    let backing = Arc::clone(&context.visual_session.clean_plate.backing);
    let cancellation = context.cancellation.clone();
    let mut stop = || {
        cancellation
            .is_canceled()
            .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
    };
    let mut control = EffectProcessorControl::new(&mut stop);
    let gpu = if mode == ExportPreparedVisualMode::Gpu {
        let ExportGpuExecutionRuntimeState::Ready { backend, .. } =
            &mut context.visual_session.gpu_output.state
        else {
            return Err("Export Clean Plate device is unavailable".to_owned().into());
        };
        let device = Arc::clone(&backend.context);
        Some(Arc::clone(backend.clean_plate.get_or_insert_with(|| {
            Arc::new(mondrian_renderer::clean_plate::CleanPlateGpu::new(device))
        })))
    } else {
        None
    };
    let owner = demand.placement();
    let identity = TrackingIdentity {
        stage,
        revision: owner.sequence_revision,
        endpoint: owner.endpoint,
        time_base: node.position().time_base,
        grid,
        source,
    };
    let maximum_samples = (policy.effect_working_bytes / 8 / 256).max(1);
    let settings = mondrian_core::mask_data::MaskTrackingSettings::default();
    let resolve = |context: &mut ExportFrameRenderContext<'_>,
                   input: &PreparedClipEffectInputSample| {
        let closure = prepare(context, input)?;
        render_reference(timeline, context, &closure)
    };
    let track = if demand.grade().alignment()
        == mondrian_effects::clean_plate::CleanPlateAlignmentMode::Frozen
    {
        None
    } else if let Some((_, track)) = context
        .visual_session
        .clean_plate
        .track
        .as_ref()
        .filter(|(cached, _)| *cached == identity)
    {
        Some(Arc::clone(track))
    } else {
        let analyzed = demand
            .analyze_track(
                node.program(),
                CleanPlateTrackingRequest {
                    grid,
                    source_identity: source,
                    execution_grid: node.position().time_base,
                    settings,
                    maximum_samples,
                },
                |input, _| resolve(context, input),
                &mut control,
            )
            .map_err(|error| error.to_string())?;
        let analyzed = Arc::new(analyzed);
        context.visual_session.clean_plate.track = Some((identity, Arc::clone(&analyzed)));
        Some(analyzed)
    };
    let capture_grant = CleanPlateCaptureGrant {
        active_bytes: usize::try_from(active).map_err(|error| error.to_string())?,
        backing_bytes: policy.clean_plate_backing_bytes,
        band_input_bytes: usize::MAX,
        band_pixels: usize::MAX,
    };
    let backend = gpu.as_deref().map_or(CleanPlateReductionBackend::Cpu, |executor| {
        CleanPlateReductionBackend::Gpu {
            executor,
            workspace_bytes: policy
                .gpu_visual_active
                .max_active_bytes()
                .saturating_sub(resident_gpu),
        }
    });
    with_cpu_reservation(context, reserve, |context| {
        demand
            .reduce(
                node.program(),
                CleanPlateReductionRequest {
                    grid,
                    source_identity: source,
                    tracking_settings: settings,
                    maximum_tracking_samples: maximum_samples,
                    track: track.as_deref(),
                    grant: capture_grant,
                    backend,
                },
                |bytes| Backing::open(&backing, bytes, policy.clean_plate_backing_bytes),
                |input, _| resolve(context, input),
                &mut control,
            )
            .map_err(|error| format!("Export Clean Plate failed: {error}").into())
    })
}

fn render_reference(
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
    result.ok_or_else(|| "Export Clean Plate reference did not produce a working raster".to_owned())
}

fn source_identity(
    timeline: &TimelineExportSnapshot,
    visual: &PreparedTimelineVisualSnapshot,
) -> Result<EffectTemporalSourceIdentity, String> {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.export-clean-plate-source.v1");
    hasher.update(
        serde_json::to_vec(&timeline.color_environment).map_err(|error| error.to_string())?,
    );
    hasher.update(visual.effect_registry_revision().to_le_bytes());
    for id in visual.sequence_ids() {
        let program = visual.program_by_id(*id).ok_or("frozen Export program is missing")?;
        hasher.update(id.0.as_bytes());
        hasher.update(program.visual_author_fingerprint());
    }
    let mut media = timeline.media.iter().collect::<Vec<_>>();
    media.sort_by_key(|(id, _)| id.0);
    for (id, source) in media {
        hasher.update(id.0.as_bytes());
        hasher.update(serde_json::to_vec(source).map_err(|error| error.to_string())?);
    }
    Ok(EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(hasher.finalize().into()))
}

fn frame_bytes(width: u32, height: u32) -> Result<u64, String> {
    (u64::from(width) * u64::from(height))
        .checked_mul(16)
        .ok_or_else(|| "Export Clean Plate raster byte count overflow".to_owned())
}

fn checked_add(a: u64, b: u64) -> Result<u64, String> {
    a.checked_add(b)
        .ok_or_else(|| "Export Clean Plate working set overflow".to_owned())
}

struct Backing {
    file: File,
    active: Arc<AtomicU64>,
    bytes: u64,
}

impl Backing {
    fn open(active: &Arc<AtomicU64>, bytes: u64, grant: u64) -> io::Result<Self> {
        active
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes).filter(|sum| *sum <= grant)
            })
            .map_err(|_| {
                io::Error::other("Export Clean Plate temporary backing exceeds its grant")
            })?;
        let file = tempfile::tempfile().inspect_err(|_| {
            active.fetch_sub(bytes, Ordering::Relaxed);
        })?;
        Ok(Self { file, active: Arc::clone(active), bytes })
    }
}

impl Drop for Backing {
    fn drop(&mut self) {
        self.active.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

impl Read for Backing {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file.read(buffer)
    }
}

impl Write for Backing {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.file.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for Backing {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

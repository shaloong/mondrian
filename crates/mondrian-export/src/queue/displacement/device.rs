//! Device-scoped prefix turns. A turn inherits the parent's device and
//! resource pool, but owns an empty frame table that retires after scatter.
use super::*;
use mondrian_core::ImageSampling;
use mondrian_renderer::{
    time_displacement_gpu::TimeDisplacementGpu,
    time_displacement_host::{displacement_residency, publish_displacement, DisplacementPicture},
    GpuVisualFrameExecutionResourceGrant as Grant,
};

type Error = ExportPreparedVisualError;
type Frame = (DisplacementPicture, ImageSampling);

fn backend<'a>(
    context: &'a mut ExportFrameRenderContext<'_>,
) -> Result<&'a mut ExportGpuOutputBackend, Error> {
    match &mut context.visual_session.gpu_output.state {
        ExportGpuExecutionRuntimeState::Ready { backend, .. } => Ok(backend),
        _ => Err(Error::TemporalPictureRefused(
            "displacement GPU runtime is unavailable".into(),
        )),
    }
}

fn subtract(grant: Grant, bytes: u64, textures: u64) -> Result<Grant, Error> {
    let failed =
        || Error::TemporalPictureRefused("displacement prefix exceeds the device grant".to_owned());
    Ok(Grant::new(
        grant.max_active_bytes().checked_sub(bytes).ok_or_else(failed)?,
        grant.max_active_textures().checked_sub(textures).ok_or_else(failed)?,
    ))
}

fn picture(
    render: &Render<'_>,
    context: &mut ExportFrameRenderContext<'_>,
    sample: &PreparedClipEffectInputSample,
    grant: Grant,
    plan_bytes: u64,
) -> Result<Frame, Error> {
    let closure = stage_input::prepare(render.timeline, context, render.node, sample)?;
    let cpu = add(plan_bytes, data_planes::active_bytes(&closure)?)?;
    context
        .visual_session
        .composite_scratch
        .admit_cpu_active_working_set(cpu, TimelineCpuCompositePrecision::Float32)
        .map_err(|e| e.to_string())?;
    if !prepared_export_visual_closure_supports_gpu(
        &closure,
        context.media,
        &mut context.visual_session.composite_scratch,
    ) {
        return Err(Error::TemporalPictureRefused(
            "displacement prefix cannot execute on the active device".into(),
        ));
    }
    // No detached failures may replace the outer frame table or change its
    // allocation limits. The grant is scoped to this submitted turn only.
    let backend_ref = backend(context)?;
    let temporary =
        GpuColorExecutionSession::with_resource_pool(backend_ref.runtime.resource_pool())
            .map_err(|e| e.to_string())?;
    let visual = backend_ref
        .visual
        .as_mut()
        .ok_or_else(|| "missing displacement visual executor".to_owned())?;
    let previous = visual.replace_resource_grant(grant);
    let saved = std::mem::replace(&mut backend_ref.runtime, temporary);
    let saved_grant = std::mem::replace(
        &mut context.visual_session.gpu_output.visual_active_grant,
        grant,
    );
    let execution = auxiliary::with_cpu_reservation(context, plan_bytes, |context| {
        let mut adapter = ExportPreparedVisualAdapter {
            context,
            timeline: render.timeline,
            root_target: None,
            mode: ExportPreparedVisualMode::Gpu,
        };
        let output =
            execute_prepared_visual_closure(&closure, &mut adapter).map_err(|e| match e {
                PreparedVisualExecutionError::Adapter(error) => error,
                PreparedVisualExecutionError::Structure(error) => {
                    Error::Execution(error.to_string())
                }
            })?;
        let PreparedExportVisualOutput::EffectInputGpu(frame, sampling) = output else {
            return Err(Error::Execution("missing detached GPU input".to_owned()));
        };
        let picture = DisplacementPicture::take(
            &mut backend(context)?.runtime,
            &frame,
            render.node.color_context().working_color_space(),
        )?;
        Ok((picture, sampling))
    });
    context.visual_session.gpu_output.visual_active_grant = saved_grant;
    let backend = backend(context)?;
    backend.runtime = saved;
    let visual = backend
        .visual
        .as_mut()
        .ok_or_else(|| "displacement lost the visual executor".to_owned())?;
    visual.replace_resource_grant(previous);
    visual.clear_frame_resources();
    execution
}

pub(super) fn render(
    render: Render<'_>,
    context: &mut ExportFrameRenderContext<'_>,
) -> Result<(GpuColorFrameHandle, ImageSampling), Error> {
    let cancel = context.cancellation;
    let grant = context.visual_session.gpu_output.visual_active_grant;
    let b = backend(context)?;
    let (bytes, count) = displacement_residency(&mut b.runtime)?;
    let available = subtract(grant, bytes, count)?;
    let gpu = Arc::clone(&b.context);
    let kernel = Arc::clone(
        b.displacement
            .get_or_insert_with(|| Arc::new(TimeDisplacementGpu::new(&gpu.device))),
    );
    let program = render.node.program();
    let current = render.demand.current_input(program)?;
    let (center, sampling) = picture(&render, context, &current, available, 0)?;
    let descriptor = center.descriptor();
    let extent = EffectFrameExtent::new(descriptor.width, descriptor.height);
    let plan = render.demand.freeze(extent, sampling, render.map, render.private_bytes, || {
        cancel.is_canceled()
    })?;
    let center_bytes = u64::from(descriptor.width) * u64::from(descriptor.height) * 16;
    let mut center = plan
        .samples()
        .iter()
        .any(|s| s.time() == render.demand.placement().clip_time)
        .then_some(center);
    let reserved = TimeDisplacementGpu::working_set_bytes(&plan);
    let remaining = subtract(available, reserved, 1)?;
    if center.is_some() {
        subtract(remaining, center_bytes, 1)?;
    }
    let mut scatter = kernel
        .accumulator(&gpu.device, &plan, available.max_active_bytes())
        .map_err(|e| Error::TemporalPictureRefused(e.to_string()))?;
    for sample in plan.samples() {
        if cancel.is_canceled() {
            return Err(Error::Execution("displacement canceled".to_owned()));
        }
        let (picture, grid) = if sample.time() == render.demand.placement().clip_time {
            (
                center.take().ok_or_else(|| "duplicate displacement center".to_owned())?,
                sampling,
            )
        } else {
            let grant = if center.is_some() {
                subtract(remaining, center_bytes, 1)?
            } else {
                remaining
            };
            let input = render.demand.input(program, sample)?;
            picture(
                &render,
                context,
                &input,
                grant,
                plan.retained_bytes() as u64,
            )?
        };
        scatter
            .push(
                &gpu.queue,
                sample.time(),
                picture.texture(),
                grid,
                Instant::now() + EXPORT_GPU_READBACK_TIMEOUT,
                cancel,
            )
            .map_err(|e| Error::TemporalPictureRefused(e.to_string()))?;
    }
    let output = scatter
        .finish(cancel)
        .map_err(|e| Error::TemporalPictureRefused(e.to_string()))?;
    let handle = publish_displacement(
        &mut backend(context)?.runtime,
        &gpu.device,
        output,
        descriptor,
    )?;
    Ok((handle, sampling))
}

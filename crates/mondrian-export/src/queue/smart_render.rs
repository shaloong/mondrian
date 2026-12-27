use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn try_execute_smart_render(
    job: &RenderJob,
    timeline: &TimelineExportSnapshot,
    delivery: &ResolvedExportDeliveryContract,
    range: TimelineRenderRange,
    audio_input: &TimelineAudioInput,
    validation_contract: &ProducedArtifactValidation,
    output_path: &Path,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
) -> Result<Option<ExportSmartRenderEvidence>, JobExecutionResult> {
    if job.config.broadcast_qc.is_some() {
        return Ok(None);
    }
    if delivery.field_order != mondrian_core::timeline_data::FieldOrder::Progressive {
        tracing::debug!("Smart Render is not qualified for field-woven output");
        return Ok(None);
    }
    let selected_range = range.time_range().map_err(JobExecutionResult::Failed)?;
    let plan = match crate::smart_render::qualify_smart_render(
        &job.config,
        timeline,
        delivery,
        selected_range,
        range.total_frames,
    ) {
        Ok(plan) => plan,
        Err(blocker) => {
            tracing::debug!(
                ?blocker,
                "Smart Render eligibility rejected; using pixel render"
            );
            return Ok(None);
        }
    };
    let ResolvedExportArtifactEncoding::MediaFile { container, audio, .. } = &delivery.artifact
    else {
        return Ok(None);
    };
    let ProducedArtifactValidation::MediaFile(expectations) = validation_contract else {
        return Ok(None);
    };
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel) {
        return Err(JobExecutionResult::Cancelled);
    }
    let source_packets = match mondrian_media::capture_video_packet_identity_cancellable(
        &plan.path,
        Some(plan.video_stream_index),
        cancel,
    ) {
        Ok(identity) if identity.first_packet_is_key => identity,
        Ok(_) => {
            tracing::debug!(
                asset_id = %plan.asset_id,
                "Smart Render source does not begin on an independently decodable packet"
            );
            return Ok(None);
        }
        Err(mondrian_media::VideoPacketIdentityError::Canceled) => {
            return Err(JobExecutionResult::Cancelled);
        }
        Err(error) => {
            tracing::debug!(%error, "Smart Render source packet identity unavailable");
            return Ok(None);
        }
    };
    let current_fingerprint = MediaFileFingerprint::capture(&plan.path);
    if current_fingerprint != plan.source_fingerprint {
        tracing::debug!(
            asset_id = %plan.asset_id,
            expected = ?plan.source_fingerprint,
            actual = ?current_fingerprint,
            "Smart Render source revision changed before remux"
        );
        return Ok(None);
    }

    let mut command = mondrian_media::ffmpeg_command()
        .map_err(|error| JobExecutionResult::Failed(error.to_string()))?;
    let resource_policy = execution_gate.resource_policy();
    apply_external_filter_thread_args(&mut command, resource_policy);
    apply_external_codec_thread_args(&mut command, resource_policy);
    command
        .arg("-y")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(&plan.path);
    match audio_input {
        TimelineAudioInput::PcmFile { path, sample_rate, channel_layout, .. } => {
            let Some(layout) = ffmpeg_audio_channel_layout(*channel_layout) else {
                return Ok(None);
            };
            apply_external_codec_thread_args(&mut command, resource_policy);
            command
                .arg("-f")
                .arg("f32le")
                .arg("-ar")
                .arg(sample_rate.to_string())
                .arg("-channel_layout")
                .arg(layout)
                .arg("-ac")
                .arg(channel_layout.channel_count().to_string())
                .arg("-i")
                .arg(path);
        }
        TimelineAudioInput::Silent { sample_rate, channel_layout, analysis } => {
            let Some(layout) = ffmpeg_audio_channel_layout(*channel_layout) else {
                return Ok(None);
            };
            apply_external_codec_thread_args(&mut command, resource_policy);
            command.arg("-f").arg("lavfi").arg("-i").arg(format!(
                "anullsrc=channel_layout={layout}:sample_rate={sample_rate},atrim=end_sample={}",
                analysis.sample_frames
            ));
        }
        TimelineAudioInput::Disabled => {}
    }
    command
        .arg("-map")
        .arg(format!("0:{}", plan.video_stream_index))
        .arg("-c:v")
        .arg("copy");
    match audio_input {
        TimelineAudioInput::PcmFile { .. } | TimelineAudioInput::Silent { .. } => {
            // The admitted full-source video and generated audio are finite.
            // Preserve the complete coded video when audio packet timing rounds.
            command.arg("-map").arg("1:a:0");
            apply_audio_codec_args(&mut command, audio);
        }
        TimelineAudioInput::Disabled => {
            command.arg("-an");
        }
    }
    apply_external_codec_thread_args(&mut command, resource_policy);
    command.arg("-f").arg(container_format(container)).arg(output_path);

    if !execution_gate.wait_at_boundary(ExportProgressPhase::Encoding, cancel) {
        return Err(JobExecutionResult::Cancelled);
    }
    report(ExportProgress::encoding(0.90));
    let output = mondrian_media::run_supervised_command(
        &mut command,
        None,
        SupervisedProcessPolicy {
            stdout: SupervisedStreamCapture::Drain,
            stderr: SupervisedStreamCapture::Tail { limit_bytes: 64 * 1024 },
            ..SupervisedProcessPolicy::default()
        },
        cancel,
    );
    let output = match output {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            tracing::debug!(
                status = %output.status,
                stderr = %String::from_utf8_lossy(&output.stderr),
                "Smart Render remux failed; using pixel render"
            );
            return Ok(None);
        }
        Err(error) if error.has_cleanup_failure() => {
            return Err(process_supervision_failure("Smart Render remux", error));
        }
        Err(_) if cancel.is_canceled() => return Err(JobExecutionResult::Cancelled),
        Err(error) => {
            tracing::debug!(%error, "Smart Render remux supervision failed");
            return Ok(None);
        }
    };
    drop(output);
    let copied_packets = match mondrian_media::capture_video_packet_identity_cancellable(
        output_path,
        None,
        cancel,
    ) {
        Ok(identity) => identity,
        Err(mondrian_media::VideoPacketIdentityError::Canceled) => {
            return Err(JobExecutionResult::Cancelled);
        }
        Err(error) => {
            tracing::debug!(%error, "Smart Render output packet identity unavailable");
            return Ok(None);
        }
    };
    if source_packets.packet_count != copied_packets.packet_count
        || source_packets.payload_bytes != copied_packets.payload_bytes
        || source_packets.payload_digest != copied_packets.payload_digest
    {
        tracing::debug!(
            source_packets = source_packets.packet_count,
            output_packets = copied_packets.packet_count,
            "Smart Render packet identity changed during remux"
        );
        return Ok(None);
    }
    if !smart_render_validation_allows_completion(
        validate_export_output_cancellable(output_path, expectations, cancel),
        cancel,
    )? {
        return Ok(None);
    }
    if let Err(reason) = validate_snapshot_media_revisions(timeline) {
        tracing::debug!(%reason, "Smart Render source revision changed before completion");
        return Ok(None);
    }
    Ok(Some(ExportSmartRenderEvidence {
        source_asset_id: plan.asset_id,
        packet_count: source_packets.packet_count,
        payload_bytes: source_packets.payload_bytes,
        packet_identity_verified: true,
    }))
}

pub(super) fn validation_failure_prevents_fallback(
    error: &crate::validator::ExportValidationError,
) -> bool {
    match error {
        crate::validator::ExportValidationError::CommandAdmission(_) => true,
        crate::validator::ExportValidationError::Process { source, .. } => {
            source.has_cleanup_failure()
        }
        crate::validator::ExportValidationError::ProbeOutput { output, .. } => {
            !output.cleanup.all_resources_released()
        }
        _ => false,
    }
}

pub(super) fn smart_render_validation_allows_completion(
    result: Result<crate::validator::ExportOutputProbe, crate::validator::ExportValidationError>,
    cancel: &ExecutionCancellationToken,
) -> Result<bool, JobExecutionResult> {
    match result {
        Ok(_) => Ok(true),
        Err(error) if validation_failure_prevents_fallback(&error) => {
            Err(JobExecutionResult::Failed(error.to_string()))
        }
        Err(_) if cancel.is_canceled() => Err(JobExecutionResult::Cancelled),
        Err(error) => {
            tracing::debug!(%error, "Smart Render output contract validation failed");
            Ok(false)
        }
    }
}

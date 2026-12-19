use super::gpu_output::{
    accept_export_gpu_readback_poll, build_export_gpu_output_runtime,
    export_gpu_error_requires_backend_backoff, export_gpu_readback_poll_timeout,
    with_mapped_readback,
};
mod native_parameter_capacity;
mod native_reprepare;
mod native_transport_output;
mod native_vst3_surround;
mod processor_sources;
mod published_clap_reprepare;
mod published_vst3_static;
mod transition_sources;

#[test]
fn smart_render_unclosed_probe_cannot_request_pixel_fallback() {
    for canceled in [false, true] {
        let cancellation = mondrian_core::ExecutionCancellationToken::new();
        if canceled {
            cancellation.cancel();
        }
        let error = crate::validator::ExportValidationError::Process {
            operation: "artifact verification",
            source: mondrian_media::SupervisedProcessError::WorkerClosure {
                stage: mondrian_media::SupervisedProcessStage::StdoutDrain,
                detail: "worker remains active".to_owned(),
            },
        };
        assert!(matches!(
            super::smart_render_validation_allows_completion(Err(error), &cancellation),
            Err(super::JobExecutionResult::Failed(detail)) if detail.contains("worker remains active")
        ));
    }
}

#[test]
fn canceled_process_with_unclosed_resources_remains_failed() {
    let error = mondrian_media::SupervisedProcessError::Cleanup {
        primary: Box::new(mondrian_media::SupervisedProcessError::Canceled {
            stage: mondrian_media::SupervisedProcessStage::Wait,
        }),
        cleanup: Box::new(mondrian_media::SupervisedProcessCleanupReceipt {
            native_exit_observed: false,
            kill_error: None,
            wait_error: None,
            deadline_exceeded: true,
            stdin_error: None,
            stdout_error: Some("worker remains active".to_owned()),
            stderr_error: None,
        }),
        termination: Box::default(),
    };
    assert!(matches!(
        super::process_supervision_failure("encoder", error),
        super::JobExecutionResult::Failed(detail) if detail.contains("worker remains active")
    ));
}

#[test]
fn canceled_process_with_consumed_resources_remains_cancelled() {
    assert!(matches!(
        super::process_supervision_failure(
            "encoder",
            mondrian_media::SupervisedProcessError::Canceled {
                stage: mondrian_media::SupervisedProcessStage::Wait,
            },
        ),
        super::JobExecutionResult::Cancelled
    ));
}

#[test]
fn external_encoder_thread_grants_apply_to_each_file() {
    if !ffmpeg_is_available_for_test() {
        eprintln!("skipping external encoder threading test: FFmpeg unavailable");
        return;
    }
    let directory = tempfile::tempdir().expect("temporary threading artifact");
    let path = directory.path().join("thread-grant.mp4");
    let policy = service::ExportExecutionResourcePolicy {
        ffmpeg_filter_threads: 2,
        ffmpeg_codec_threads: 2,
        ..service::ExportExecutionResourcePolicy::default()
    };
    let mut command = mondrian_media::ffmpeg_command().expect("admit threading encoder");
    command.args(["-y", "-hide_banner", "-loglevel", "info"]);
    super::apply_external_filter_thread_args(&mut command, policy);
    super::apply_external_codec_thread_args(&mut command, policy);
    command.args([
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=640x360:rate=30:duration=0.1",
    ]);
    super::apply_external_codec_thread_args(&mut command, policy);
    command.args([
        "-f",
        "lavfi",
        "-i",
        "anullsrc=sample_rate=48000:channel_layout=stereo",
    ]);
    super::apply_external_codec_thread_args(&mut command, policy);
    command.args([
        "-map",
        "0:v:0",
        "-map",
        "1:a:0",
        "-c:v",
        "libx264",
        "-c:a",
        "aac",
        "-shortest",
    ]);
    let encoded = command.arg(&path).output().expect("run threading encoder");
    let stderr = String::from_utf8_lossy(&encoded.stderr);
    assert!(encoded.status.success(), "{stderr}");
    // Observe the actual codec, not just the requested CLI argument. A
    // threads option attached only to an input leaves x264's output pool
    // at its topology-derived default instead of this frozen grant.
    assert!(
        stderr.contains("threads=2 "),
        "missing observed x264 thread grant: {stderr}"
    );
    let mut verify = mondrian_media::ffmpeg_command().expect("admit independent full decode");
    super::apply_external_filter_thread_args(&mut verify, policy);
    super::apply_external_codec_thread_args(&mut verify, policy);
    verify.arg("-hide_banner").arg("-loglevel").arg("error").arg("-i").arg(&path);
    super::apply_external_codec_thread_args(&mut verify, policy);
    let decoded = verify
        .args(["-map", "0:v:0", "-map", "0:a:0", "-f", "null", "-"])
        .output()
        .expect("full video/audio decode");
    assert!(
        decoded.status.success(),
        "{}",
        String::from_utf8_lossy(&decoded.stderr)
    );
}

fn ffmpeg_is_available_for_test() -> bool {
    let mut command = mondrian_media::ffmpeg_command().expect("admit test FFmpeg command");
    // Only the unqualified resolver emits this bare search-path name.
    // Packaged and qualified commands must never turn a launch failure into a skip.
    let development_search_path = command.get_program() == std::ffi::OsStr::new("ffmpeg");
    match command.arg("-version").output() {
        Ok(output) => {
            assert!(
                output.status.success(),
                "FFmpeg version probe failed: {:?}",
                output
            );
            true
        }
        Err(error) if development_search_path && error.kind() == std::io::ErrorKind::NotFound => {
            false
        }
        Err(error) => panic!("FFmpeg version probe could not execute: {error}"),
    }
}

#[cfg(feature = "validation")]
#[test]
fn smart_render_admission_rejection_never_requests_pixel_fallback() {
    for canceled in [false, true] {
        let error = mondrian_media::FfmpegCommandError::from(
            mondrian_media::QualifiedFfmpegToolchainError::CapsuleNamespaceChanged,
        );
        let cancellation = mondrian_core::ExecutionCancellationToken::new();
        if canceled {
            cancellation.cancel();
        }
        let result =
            super::smart_render_validation_allows_completion(Err(error.into()), &cancellation);
        assert!(
            matches!(result, Err(super::JobExecutionResult::Failed(message)) if message.contains("capsule namespace"))
        );
    }
}

#[test]
fn smart_render_output_mismatch_retains_pixel_fallback() {
    assert!(matches!(
        super::smart_render_validation_allows_completion(
            Err(crate::validator::ExportValidationError::Output(
                "codec mismatch".to_owned()
            )),
            &mondrian_core::ExecutionCancellationToken::new(),
        ),
        Ok(false)
    ));
}

use super::*;
use crate::preset::{
    Av1Profile, ExportChromaSampling, ExportParameter, ExportVideoSignal, HevcProfile,
    ProResProfile, TimelineExportRange, VideoRateControl,
};
use mondrian_core::automation::{PropertyHost, PropertyMutation, PropertyValue};
use mondrian_core::timeline_data::{
    AssetColorPayload, AssetMediaInterpretation, MediaColorInterpretation,
    MediaRangeInterpretation, MediaSignalRange,
};
use mondrian_core::types::{AssetId, BlendMode, FramePosition};
use mondrian_core::{JobId, VideoContentLightMetadata, VideoMasteringDisplayMetadata};
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, compile_reference_effect_graph,
    compile_reference_render_graph, compiled_effect_graph_supports_rgba_f32_with_domain_processor,
    CompiledEffectGraph, EffectColorDomain, EffectGraphBuilderState, EffectNodeExt, EffectRenderOp,
    EffectRenderPlan, MaskOp, MaskShape, PreparedEffectProgram,
};
use mondrian_renderer::color::ProgramOutputRole;
use mondrian_timeline::clip::Clip;
use mondrian_timeline::sequence::{MissingColorMetadataPolicy, Sequence, StaticHdrMetadataPolicy};
use mondrian_timeline::track::Track;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex as StdMutex};
use std::time::Duration;

fn tt(frame: i64, time_base: Rational) -> TimelineTime {
    TimelineTime::from_frame_position(FramePosition::new(frame, time_base))
        .expect("valid test time")
}

fn open_execution_gate() -> service::ExportExecutionGate {
    service::ExportExecutionGate::always_open_for_test()
}

#[test]
fn export_cpu_rgba_decode_delegates_to_source_frame_preparation() {
    let queue_source = include_str!("mod.rs");
    let decode = queue_source
        .split("fn decode_video_layer_scaled")
        .nth(1)
        .and_then(|suffix| suffix.split("fn compute_timeline_render_range").next())
        .expect("export video decode implementation");

    assert_eq!(
        decode.matches("prepare_decoded_cpu_source_frame(").count(),
        1
    );
    assert!(!decode.contains("CpuEncodedFloatColorFrame"));
    assert!(!decode.contains("LinearFloatSource"));
    assert!(!decode.contains("normalize_alpha"));
}

fn preflight_timeline_visual_range(
    timeline: &TimelineExportSnapshot,
    range: TimelineRenderRange,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    visual_session: &mut ExportVisualRenderSession,
) -> Result<(), JobExecutionResult> {
    visual_session
        .prepare_reference_range(&timeline.sequence, &timeline.sequences, range)
        .map_err(JobExecutionResult::Failed)?;
    preflight_timeline_visual_range_at_resolution(
        timeline,
        range,
        timeline.sequence.settings.field_order,
        timeline.sequence.settings.resolution,
        timeline
            .sequence
            .settings
            .root_program_color_context(&timeline.color_environment)
            .map_err(|error| {
                JobExecutionResult::Failed(format!("invalid root Program color context: {error}"))
            })?,
        cancel,
        || execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel),
        visual_session,
    )
}

#[test]
fn export_materializer_has_no_raw_sequence_relookup_seam() {
    let queue_source = include_str!("mod.rs");
    let context = queue_source
        .split("struct ExportFrameRenderContext")
        .nth(1)
        .and_then(|suffix| suffix.split("struct ExportDecodeCacheKey").next())
        .expect("Export materialization context source");
    let materializer = queue_source
        .split("fn render_prepared_visual_node_into")
        .nth(1)
        .and_then(|suffix| suffix.split("fn resolve_export_input_video_range").next())
        .expect("Export materializer source");
    let effect_planner = include_str!("visual_effect_execution.rs");

    for source in [context, materializer, effect_planner] {
        assert!(!source.contains("TimelineExportSnapshot"));
        assert!(!source.contains("mondrian_timeline::sequence::Sequence"));
        assert!(!source.contains("context.timeline"));
        assert!(!source.contains("export_sequence_by_id"));
        assert!(!source.contains(".settings.resolution"));
        assert!(!source.contains(".settings.preview.resolution_scale"));
        assert!(!source.contains(".settings.title_safe_margin"));
    }
}

#[test]
fn export_gpu_backoff_is_scoped_to_one_queue_attempt() {
    let mut runtime = ExportGpuExecutionRuntime {
        attempt_generation: 7,
        next_device_generation: 3,
        resource_pool_options: GpuColorFrameWgpuResourcePoolOptions::default(),
        visual_active_grant: GpuVisualFrameExecutionResourceGrant::default(),
        active_output_grant: RenderGpuOutputExecutionResourceGrant::default(),
        adapter_evidence: ExportGpuAdapterEvidenceState::Cold,
        state: ExportGpuExecutionRuntimeState::Backoff { attempt_generation: 7 },
    };

    runtime.begin_attempt(7);
    assert!(matches!(
        runtime.state,
        ExportGpuExecutionRuntimeState::Backoff { attempt_generation: 7 }
    ));

    runtime.begin_attempt(8);
    assert_eq!(runtime.attempt_generation, 8);
    assert_eq!(runtime.next_device_generation, 3);
    assert!(matches!(
        runtime.state,
        ExportGpuExecutionRuntimeState::Cold
    ));
}

#[test]
fn export_gpu_active_working_set_rejection_remains_explicit() {
    let breakdown = ExportGpuOutputFallbackBreakdown::default()
        .add_reason(ExportGpuOutputFallbackReason::ActiveWorkingSetRejected);

    assert_eq!(breakdown.active_working_set_rejected, 1);
    assert_eq!(breakdown.record_boundary_failed, 0);
    assert_eq!(breakdown.total(), 1);
}

#[test]
fn route_local_gpu_output_failures_do_not_poison_required_gpu_execution() {
    for reason in [
        ExportGpuOutputFallbackReason::RecordBoundaryFailed,
        ExportGpuOutputFallbackReason::ActiveWorkingSetRejected,
        ExportGpuOutputFallbackReason::MissingReadbackBuffer,
        ExportGpuOutputFallbackReason::ReadbackMapFailed,
        ExportGpuOutputFallbackReason::ReadbackUnpackFailed,
    ] {
        assert!(!export_gpu_error_requires_backend_backoff(
            &ExportGpuOutputExecutionError::Fallback(reason)
        ));
    }
    assert!(!export_gpu_error_requires_backend_backoff(
        &ExportGpuOutputExecutionError::Packing(
            ExportFramePackingError::InvalidRgbaComponentCount { components: 3 }
        )
    ));
    assert!(!export_gpu_error_requires_backend_backoff(
        &ExportGpuOutputExecutionError::Canceled
    ));
    assert!(export_gpu_error_requires_backend_backoff(
        &ExportGpuOutputExecutionError::DeviceTimedOut
    ));
}

#[test]
fn gpu_readback_wait_is_cancellable_and_bounded_by_monotonic_deadline() {
    assert_eq!(EXPORT_GPU_READBACK_TIMEOUT, Duration::from_secs(30));
    let now = Instant::now();
    assert_eq!(
        export_gpu_readback_poll_timeout(true, now, now + Duration::from_secs(1)),
        Err(ExportGpuOutputExecutionError::Canceled)
    );
    assert_eq!(
        export_gpu_readback_poll_timeout(false, now, now),
        Err(ExportGpuOutputExecutionError::DeviceTimedOut)
    );
    assert_eq!(
        export_gpu_readback_poll_timeout(false, now, now + EXPORT_GPU_READBACK_POLL_SLICE * 2,),
        Ok(EXPORT_GPU_READBACK_POLL_SLICE)
    );
    assert_eq!(
        export_gpu_readback_poll_timeout(false, now, now + EXPORT_GPU_READBACK_POLL_SLICE / 2,),
        Ok(EXPORT_GPU_READBACK_POLL_SLICE / 2)
    );
    assert_eq!(
        accept_export_gpu_readback_poll(Err(wgpu::PollError::Timeout)),
        Ok(()),
        "one bounded device-poll slice timing out is not the 30-second readback deadline"
    );
    assert_eq!(
        accept_export_gpu_readback_poll(Err(wgpu::PollError::WrongSubmissionIndex(2, 1))),
        Err(ExportGpuOutputExecutionError::Fallback(
            ExportGpuOutputFallbackReason::ReadbackMapFailed
        ))
    );
}

#[test]
#[ignore = "requires a real GPU"]
fn mapped_readback_releases_view_and_mapping_after_rejection_and_cancellation() {
    let runtime = TokioRuntimeBuilder::new_current_thread().enable_all().build().expect("runtime");
    let context = runtime.block_on(GpuContext::new()).expect("physical adapter");
    eprintln!(
        "borrowed readback adapter: {:?}",
        context.adapter.get_info()
    );
    let buffer = context.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("borrowed-export-readback"),
        size: 16,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let values = [1.0_f32, 0.5, f32::NAN, 1.0];
    let bytes: Vec<_> = values.into_iter().flat_map(f32::to_le_bytes).collect();
    context.queue.write_buffer(&buffer, 0, &bytes);
    let submission = context.queue.submit([]);
    let cancellation = ExecutionCancellationToken::new();
    let error = with_mapped_readback(
        &context.device,
        &buffer,
        &submission,
        &cancellation,
        Instant::now() + Duration::from_secs(30),
        |mapped| {
            ExportFrameContract::EncodedRgba16Unorm
                .pack_rgba32float_readback(mapped, 1, 1, 16)
                .map_err(Into::into)
        },
    );
    assert_eq!(
        error,
        Err(ExportGpuOutputExecutionError::Packing(
            ExportFramePackingError::NonFiniteComponent { component_index: 2 },
        ))
    );
    let canceled = ExecutionCancellationToken::new();
    canceled.cancel();
    let error = with_mapped_readback(
        &context.device,
        &buffer,
        &submission,
        &canceled,
        Instant::now() + Duration::from_secs(30),
        |_| -> Result<(), ExportGpuOutputExecutionError> {
            panic!("canceled mapping cannot reach serialization")
        },
    );
    assert_eq!(error, Err(ExportGpuOutputExecutionError::Canceled));
    // Remapping the same physical buffer proves both views and mapping
    // leases have actually been released, including the canceled callback.
    let actual = with_mapped_readback(
        &context.device,
        &buffer,
        &submission,
        &cancellation,
        Instant::now() + Duration::from_secs(30),
        |mapped| Ok(mapped.to_vec()),
    )
    .expect("fresh mapping after rejection and cancellation");
    assert_eq!(actual, bytes);
}

#[test]
fn export_gpu_active_grant_reconfigures_without_reclassifying_backend_state() {
    let visual_active_grant = ExportExecutionResourcePolicy::default().gpu_visual_active;
    let mut runtime = ExportGpuExecutionRuntime {
        attempt_generation: 7,
        next_device_generation: 3,
        resource_pool_options: GpuColorFrameWgpuResourcePoolOptions::default(),
        visual_active_grant,
        active_output_grant: RenderGpuOutputExecutionResourceGrant::default(),
        adapter_evidence: ExportGpuAdapterEvidenceState::Cold,
        state: ExportGpuExecutionRuntimeState::Backoff { attempt_generation: 7 },
    };
    let policy = ExportExecutionResourcePolicy {
        gpu_output_active: RenderGpuOutputExecutionResourceGrant::new(512 * 1024 * 1024, 4),
        gpu_output_idle_per_contract: runtime.resource_pool_options.max_per_contract,
        gpu_output_idle_bytes: runtime.resource_pool_options.max_retained_bytes,
        ..ExportExecutionResourcePolicy::default()
    };

    runtime.configure(policy);

    assert_eq!(runtime.active_output_grant, policy.gpu_output_active);
    assert!(matches!(
        runtime.state,
        ExportGpuExecutionRuntimeState::Backoff { attempt_generation: 7 }
    ));
}

#[test]
fn export_gpu_visual_grant_change_rebuilds_the_backend_before_next_frame() {
    let policy = ExportExecutionResourcePolicy::default();
    let mut runtime = ExportGpuExecutionRuntime {
        attempt_generation: 7,
        next_device_generation: 3,
        resource_pool_options: GpuColorFrameWgpuResourcePoolOptions {
            max_per_contract: policy.gpu_output_idle_per_contract,
            max_retained_bytes: policy.gpu_output_idle_bytes,
        },
        visual_active_grant: GpuVisualFrameExecutionResourceGrant::new(1, 1),
        active_output_grant: policy.gpu_output_active,
        adapter_evidence: ExportGpuAdapterEvidenceState::Cold,
        state: ExportGpuExecutionRuntimeState::Backoff { attempt_generation: 7 },
    };

    runtime.configure(policy);

    assert_eq!(runtime.visual_active_grant, policy.gpu_visual_active);
    assert!(matches!(
        runtime.state,
        ExportGpuExecutionRuntimeState::Cold
    ));
}

#[test]
fn export_visual_closure_fails_closed_when_one_program_exceeds_frozen_grant() {
    let policy = service::ExportExecutionResourcePolicy {
        visual_program_entries: 1,
        visual_program_bytes: 1,
        ..service::ExportExecutionResourcePolicy::default()
    };
    let sequence = Sequence::new("oversized visual closure");
    let prepared = crate::prepare_timeline_export_dependencies(
        &sequence,
        &[],
        TimelineExportRange::EntireSequence,
        false,
    )
    .expect("prepare oversized visual closure");
    let error = match ExportVisualRenderSession::for_execution_generation(
        11,
        policy,
        prepared.execution_snapshot().visual(),
    ) {
        Ok(_) => panic!("one oversized visual program must not bypass the attempt grant"),
        Err(error) => error,
    };

    assert!(error.contains("frozen grant"));
}

fn test_working_frame(rgba: &[u8], width: u32, height: u32) -> mondrian_renderer::CpuColorFrame {
    test_working_frame_with_sampling(
        rgba,
        width,
        height,
        mondrian_core::ImageSampling::UNIT_SQUARE,
    )
}

fn test_working_frame_with_sampling(
    rgba: &[u8],
    width: u32,
    height: u32,
    sampling: mondrian_core::ImageSampling,
) -> mondrian_renderer::CpuColorFrame {
    let source = mondrian_renderer::CpuEncodedColorFrame::source_rgba8(
        width,
        height,
        ColorSpace::Rec709,
        rgba.to_vec(),
    );
    let settings = mondrian_timeline::sequence::SequenceSettings::default();
    let context = settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("default Program color context");
    let mut session = mondrian_renderer::RenderCpuColorExecutionSession::new(4);
    mondrian_renderer::color::SourceColorModule::execute_cpu(
        &mondrian_renderer::CpuSourceColorFrame::from(source),
        &context.media_input(false),
        sampling,
        &mut session,
    )
    .expect("test input transform")
    .into_frame()
}

fn test_working_color_space() -> WorkingColorSpace {
    mondrian_timeline::sequence::SequenceSettings::default()
        .color
        .working_color_space
}

fn heterogeneous_tracer_graph(middle: mondrian_effects::EffectType) -> Arc<CompiledEffectGraph> {
    let blur =
        mondrian_effects::EffectNode::with_defaults(mondrian_effects::EffectType::GaussianBlur);
    let mut middle_node = mondrian_effects::EffectNode::with_defaults(middle.clone());
    let middle_property = match &middle {
        mondrian_effects::EffectType::BasicCorrection => Some(("exposure", 0.25)),
        mondrian_effects::EffectType::Vignette => Some(("intensity", 0.45)),
        _ => None,
    };
    if let Some((property, value)) = middle_property {
        middle_node
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: middle.property_path(property),
                value: PropertyValue::Float(value),
            })
            .expect("configure heterogeneous Export middle Effect");
    }
    let mut grain =
        mondrian_effects::EffectNode::with_defaults(mondrian_effects::EffectType::Grain);
    grain
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: mondrian_effects::EffectType::Grain.property_path("amount"),
            value: PropertyValue::Float(0.1),
        })
        .expect("configure heterogeneous Export Grain");
    let effects = [blur, middle_node, grain];
    PreparedEffectProgram::prepare(&effects, &[], test_working_color_space())
        .expect("prepare heterogeneous Export test program")
        .evaluate(TimelineTime::ZERO)
        .expect("compile heterogeneous Export test graph")
}

fn heterogeneous_cpu_dag_graph() -> Arc<CompiledEffectGraph> {
    static NEXT_DEFINITION_ID: AtomicUsize = AtomicUsize::new(1);
    let definition_id = NEXT_DEFINITION_ID.fetch_add(1, Ordering::Relaxed);
    let cpu_type = mondrian_effects::EffectType::External(format!(
        "test.export.heterogeneous.cpu-dag.{definition_id}.cpu"
    ));
    let gpu_type = mondrian_effects::EffectType::External(format!(
        "test.export.heterogeneous.cpu-dag.{definition_id}.gpu"
    ));
    mondrian_effects::register_effect_definition(
        mondrian_effects::EffectDefinition::new(
            cpu_type.key(),
            "Export CPU DAG",
            Default::default(),
            mondrian_effects::EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(mondrian_effects::EffectExecutionContract {
            execution_modes: mondrian_effects::EffectExecutionModes::CPU_F32,
            ..mondrian_effects::EffectExecutionContract::IDENTITY
        })
        .with_branching_graph_builder(Arc::new(|_, _, graph| {
            let source = graph.current_output();
            let left = graph.add_unary_from(
                source,
                mondrian_effects::EffectRenderOp::ColorAdjust {
                    exposure: 0.25,
                    contrast: 1.0,
                    saturation: 1.0,
                    working_color_space: WorkingColorSpace::LinearRec709,
                },
            );
            let right = graph.add_unary_from(
                source,
                mondrian_effects::EffectRenderOp::Vignette { intensity: 0.2, feather: 0.75 },
            );
            let output = graph.add_blend(left, right, BlendMode::Screen, 0.35);
            graph.set_current_output(output);
            Ok(())
        })),
    )
    .expect("register Export CPU-DAG definition");
    mondrian_effects::register_effect_definition(
        mondrian_effects::EffectDefinition::new(
            gpu_type.key(),
            "Export GPU tail",
            Default::default(),
            mondrian_effects::EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(mondrian_effects::EffectExecutionContract {
            execution_modes: mondrian_effects::EffectExecutionModes::GPU_F32,
            determinism: mondrian_effects::EffectDeterminism::FrameSeeded,
            ..mondrian_effects::EffectExecutionContract::IDENTITY
        })
        .with_graph_builder(Arc::new(|_, _, graph| {
            graph.append_unary(mondrian_effects::EffectRenderOp::Grain { amount: 0.1 });
            Ok(())
        })),
    )
    .expect("register Export GPU-tail definition");
    PreparedEffectProgram::prepare(
        &[
            mondrian_effects::EffectNode::new(cpu_type),
            mondrian_effects::EffectNode::new(gpu_type),
        ],
        &[],
        WorkingColorSpace::LinearRec709,
    )
    .expect("prepare heterogeneous Export CPU-DAG program")
    .evaluate(TimelineTime::ZERO)
    .expect("compile heterogeneous Export CPU-DAG graph")
}

fn heterogeneous_gpu_mask_graph() -> Arc<CompiledEffectGraph> {
    let mut graph = EffectGraphBuilderState::new();
    let source = graph.source();
    let filtered = graph.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
    let mask = graph.add_mask_source(
        MaskShape::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            corner_radius: 0.0,
        },
        0.0,
        0.0,
        0.35,
    );
    let output = graph.add_mask(filtered, mask, false, MaskOp::Add);
    graph.set_current_output(output);
    compile_reference_render_graph(graph.finish()).expect("compile heterogeneous GPU Mask")
}

#[test]
fn realtime_gpu_yield_preserves_gpu_only_effect_contracts() {
    let cpu_graph = compile_reference_effect_graph(&EffectRenderPlan::default())
        .expect("compile CPU-capable identity graph");
    assert!(compiled_effect_graph_supports_cpu_float(&cpu_graph));

    let gpu_required_graph = heterogeneous_cpu_dag_graph();
    assert!(
        !compiled_effect_graph_supports_cpu_float(&gpu_required_graph),
        "a graph with a GPU-only tail must retain required GPU execution"
    );
}

fn freeze_test_heterogeneous_route(
    session: &mut ExportVisualRenderSession,
    graph: &Arc<CompiledEffectGraph>,
    placement: ExportHeterogeneousPlacement,
    extent: EffectFrameExtent,
) -> mondrian_renderer::PreparedHeterogeneousEffectRoute {
    let route = session
        .prepare_heterogeneous_route(graph, extent, placement)
        .expect("prepare heterogeneous Export test route");
    session
        .register_or_validate_route_contract(&route, placement, extent)
        .expect("freeze heterogeneous Export test route");
    route
}

#[test]
fn export_route_contract_accepts_the_prepared_cpu_dag_shape() {
    let graph = heterogeneous_cpu_dag_graph();
    let extent = EffectFrameExtent::new(4, 3);
    let mut session = ExportVisualRenderSession::for_reference_generation(
        70,
        service::ExportExecutionResourcePolicy::default(),
    );
    let route = freeze_test_heterogeneous_route(
        &mut session,
        &graph,
        ExportHeterogeneousPlacement::Media,
        extent,
    );

    assert_eq!(route.prepared_work().cpu_nodes().len(), 3);
    assert_eq!(route.prepared_work().gpu_suffix().node_ids().len(), 1);
    assert_eq!(session.heterogeneous_route_contracts.len(), 1);
}

#[test]
fn export_route_contract_accepts_typed_alpha_mask_frontier() {
    let graph = heterogeneous_gpu_mask_graph();
    let extent = EffectFrameExtent::new(4, 3);
    let mut session = ExportVisualRenderSession::for_reference_generation(
        74,
        service::ExportExecutionResourcePolicy::default(),
    );
    let route = freeze_test_heterogeneous_route(
        &mut session,
        &graph,
        ExportHeterogeneousPlacement::Media,
        extent,
    );

    assert!(
        route.prepared_work().plan().materializations().iter().any(|materialization| {
            materialization.residency().format().domain() == EffectColorDomain::AlphaMask
        })
    );
    assert_eq!(
        route.cpu_frontier_retained_bytes(),
        2 * 4 * 3 * 16
            + u64::try_from(mondrian_effects::EffectProcessorFeedbackBatch::storage_bytes())
                .expect("feedback storage fits retained-byte domain")
    );
    assert_eq!(session.heterogeneous_route_contracts.len(), 1);
}

#[test]
fn export_complete_cpu_route_wins_when_heterogeneous_route_is_also_preparable() {
    let graph = heterogeneous_tracer_graph(mondrian_effects::EffectType::BasicCorrection);
    let extent = EffectFrameExtent::new(4, 3);
    let mut session = ExportVisualRenderSession::for_reference_generation(
        71,
        service::ExportExecutionResourcePolicy::default(),
    );

    assert!(compiled_effect_graph_supports_rgba_f32_with_domain_processor(&graph));
    session
        .prepare_heterogeneous_route(&graph, extent, ExportHeterogeneousPlacement::Media)
        .expect("the same graph also has a heterogeneous route");
    assert!(
        session
            .select_heterogeneous_route(&graph, ExportHeterogeneousPlacement::Media, extent,)
            .expect("select complete CPU route")
            .is_none(),
        "a complete exact CPU route must win before any heterogeneous work starts"
    );
    assert!(session.heterogeneous_route_contracts.is_empty());
    assert_eq!(session.visual_diagnostics().cpu_compatible_effect_checks, 1);
}

#[test]
fn export_heterogeneous_transition_endpoint_remains_preflight_blocked() {
    let graph = heterogeneous_cpu_dag_graph();
    let extent = EffectFrameExtent::new(4, 3);
    let mut session = ExportVisualRenderSession::for_reference_generation(
        78,
        service::ExportExecutionResourcePolicy::default(),
    );
    let error = session
        .select_heterogeneous_route(
            &graph,
            ExportHeterogeneousPlacement::TransitionInput,
            extent,
        )
        .expect_err("Export must not borrow Preview endpoint assembly semantics");
    assert!(matches!(
        error,
        ExportHeterogeneousEffectError::UnsupportedPlacement { placement: "transition_input" }
    ));
    assert!(session.heterogeneous_route_contracts.is_empty());
}

#[test]
fn export_heterogeneous_route_admission_is_independent_of_gpu_plan_cache_pressure() {
    let graph = heterogeneous_tracer_graph(mondrian_effects::EffectType::BasicCorrection);
    let extent = EffectFrameExtent::new(4, 3);
    let nominal_policy = service::ExportExecutionResourcePolicy::default();
    let elevated_policy = service::ExportExecutionResourcePolicy {
        effect_gpu_plan_entries: 1,
        effect_gpu_plan_bytes: 1,
        ..nominal_policy
    };

    assert_eq!(
        elevated_policy.heterogeneous_route_contract_entries,
        nominal_policy.heterogeneous_route_contract_entries
    );
    assert_eq!(
        elevated_policy.heterogeneous_route_contract_bytes,
        nominal_policy.heterogeneous_route_contract_bytes
    );
    assert!(elevated_policy.effect_gpu_plan_entries < nominal_policy.effect_gpu_plan_entries);
    assert!(elevated_policy.effect_gpu_plan_bytes < nominal_policy.effect_gpu_plan_bytes);

    for (generation, policy) in [(72, nominal_policy), (73, elevated_policy)] {
        let mut session = ExportVisualRenderSession::for_reference_generation(generation, policy);
        freeze_test_heterogeneous_route(
            &mut session,
            &graph,
            ExportHeterogeneousPlacement::Media,
            extent,
        );

        assert_eq!(session.heterogeneous_route_contracts.len(), 1);
        assert_eq!(
            session.heterogeneous_route_logical_bytes(),
            service::EXPORT_HETEROGENEOUS_ROUTE_CONTRACT_LOGICAL_BYTES
        );
    }
}

#[test]
fn export_heterogeneous_route_contract_rejects_unpreflighted_shape_drift() {
    let extent = EffectFrameExtent::new(4, 3);
    let admitted = heterogeneous_tracer_graph(mondrian_effects::EffectType::BasicCorrection);
    let drifted = heterogeneous_tracer_graph(mondrian_effects::EffectType::Vignette);
    let mut session = ExportVisualRenderSession::for_reference_generation(
        72,
        service::ExportExecutionResourcePolicy::default(),
    );
    freeze_test_heterogeneous_route(
        &mut session,
        &admitted,
        ExportHeterogeneousPlacement::Media,
        extent,
    );
    session.route_contracts_sealed = true;
    let drifted_route = session
        .prepare_heterogeneous_route(&drifted, extent, ExportHeterogeneousPlacement::Media)
        .expect("prepare shape-drift probe");

    let error = session
        .register_or_validate_route_contract(
            &drifted_route,
            ExportHeterogeneousPlacement::Media,
            extent,
        )
        .expect_err("runtime route shape not frozen by preflight must fail closed");
    assert!(matches!(
        error,
        ExportHeterogeneousEffectError::RouteContractNotPreflighted { .. }
    ));
    assert_eq!(session.heterogeneous_route_contracts.len(), 1);
}

#[test]
fn export_heterogeneous_suffix_failure_is_terminal_after_cpu_prefix() {
    let generation = 73;
    let extent = EffectFrameExtent::new(4, 3);
    let frame_seed = 19;
    let graph = heterogeneous_tracer_graph(mondrian_effects::EffectType::BasicCorrection);
    let mut session = ExportVisualRenderSession::for_reference_generation(
        generation,
        service::ExportExecutionResourcePolicy::default(),
    );
    let prepared_route = freeze_test_heterogeneous_route(
        &mut session,
        &graph,
        ExportHeterogeneousPlacement::Media,
        extent,
    );
    session.route_contracts_sealed = true;
    session.composite_scratch.bind_effect_execution_generation(generation);
    let input = test_working_frame(
        &[64, 128, 192, 255].repeat(12),
        extent.width(),
        extent.height(),
    );
    let route = PreparedExportHeterogeneousElement {
        element_index: 0,
        placement: ExportHeterogeneousPlacement::Media,
        route: prepared_route,
        frame_seed,
    };
    let _failure = GpuBoundaryFailureGuard::activate();

    let error = session
        .execute_heterogeneous_element(
            &route,
            HeterogeneousCpuPrefixSource::working_frame(input.clone()),
            test_working_color_space(),
            &ExecutionCancellationToken::new(),
        )
        .expect_err("a selected suffix failure must not restart the complete graph on CPU");
    assert!(matches!(
        error,
        ExportHeterogeneousEffectError::GpuContinuation { .. }
    ));
    let diagnostics = session.visual_diagnostics();
    assert_eq!(diagnostics.heterogeneous_frames_started, 1);
    assert_eq!(diagnostics.heterogeneous_frames_completed, 0);
    assert_eq!(diagnostics.heterogeneous_terminal_failures, 1);
    assert!(diagnostics.last_heterogeneous_completion.is_none());
}

#[test]
fn export_heterogeneous_prestart_cancellation_never_starts_cpu_prefix() {
    let generation = 75;
    let extent = EffectFrameExtent::new(4, 3);
    let graph = heterogeneous_tracer_graph(mondrian_effects::EffectType::BasicCorrection);
    let mut session = ExportVisualRenderSession::for_reference_generation(
        generation,
        service::ExportExecutionResourcePolicy::default(),
    );
    let prepared_route = freeze_test_heterogeneous_route(
        &mut session,
        &graph,
        ExportHeterogeneousPlacement::Media,
        extent,
    );
    session.route_contracts_sealed = true;
    session.composite_scratch.bind_effect_execution_generation(generation);
    let input = test_working_frame(
        &[48, 112, 208, 255].repeat(12),
        extent.width(),
        extent.height(),
    );
    let route = PreparedExportHeterogeneousElement {
        element_index: 0,
        placement: ExportHeterogeneousPlacement::Media,
        route: prepared_route,
        frame_seed: 29,
    };
    let cancellation = ExecutionCancellationToken::new();
    cancellation.cancel();

    let error = session
        .execute_heterogeneous_element(
            &route,
            HeterogeneousCpuPrefixSource::working_frame(input.clone()),
            test_working_color_space(),
            &cancellation,
        )
        .expect_err("pre-start cancellation must stop before Effect pixels");
    assert!(matches!(
        error,
        ExportHeterogeneousEffectError::Canceled { checkpoint: "before_cpu_prefix" }
    ));
    let diagnostics = session.visual_diagnostics();
    assert_eq!(diagnostics.heterogeneous_frames_started, 0);
    assert_eq!(diagnostics.heterogeneous_terminal_failures, 0);
}

#[test]
fn export_heterogeneous_completion_preserves_frame_contract_and_matches_cpu_reference() {
    let generation = 74;
    let extent = EffectFrameExtent::new(4, 3);
    let frame_seed = 23;
    let graph = heterogeneous_tracer_graph(mondrian_effects::EffectType::BasicCorrection);
    let mut session = ExportVisualRenderSession::for_reference_generation(
        generation,
        service::ExportExecutionResourcePolicy::default(),
    );
    if session.gpu_output.ensure_ready().is_err() {
        eprintln!("skipping Export heterogeneous integration test: no GPU adapter available");
        return;
    }
    let prepared_route = freeze_test_heterogeneous_route(
        &mut session,
        &graph,
        ExportHeterogeneousPlacement::Media,
        extent,
    );
    session.route_contracts_sealed = true;
    session.composite_scratch.bind_effect_execution_generation(generation);
    let sampling = mondrian_core::ImageSampling::new(
        mondrian_core::SampleAspectRatio::new(4, 3).unwrap(),
        [Rational::new(1, 2), Rational::new(2, 3)],
    )
    .unwrap();
    let input = test_working_frame_with_sampling(
        &[32, 96, 224, 255].repeat(12),
        extent.width(),
        extent.height(),
        sampling,
    );
    let working_color_space = mondrian_timeline::sequence::SequenceSettings::default()
        .color
        .working_color_space;
    let expected = apply_compiled_effect_graph_rgba_f32(
        mondrian_effects::EffectFloatFrameView::new(
            mondrian_effects::EffectFrameExtent::new(extent.width(), extent.height()),
            mondrian_effects::EffectValueFormat::new(
                mondrian_effects::EffectWorkingPrecision::Float32,
                mondrian_effects::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            input.rgba_f32().sampling,
            &input.rgba_f32().data,
        ),
        &graph,
        frame_seed,
    )
    .expect("complete CPU reference");
    let route = PreparedExportHeterogeneousElement {
        element_index: 0,
        placement: ExportHeterogeneousPlacement::Media,
        route: prepared_route,
        frame_seed,
    };

    let output = session
        .execute_heterogeneous_element(
            &route,
            HeterogeneousCpuPrefixSource::working_frame(input.clone()),
            working_color_space,
            &ExecutionCancellationToken::new(),
        )
        .expect("complete Export heterogeneous route");
    assert_eq!(output.rgba_f32().sampling, sampling);
    assert_eq!(output.descriptor(), input.descriptor());
    for (actual, expected) in output.rgba_f32().data.iter().zip(expected.iter()) {
        for channel in 0..4 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= 2.0e-5,
                "channel {channel}: actual={} expected={}",
                actual[channel],
                expected[channel]
            );
        }
    }
    let diagnostics = session.visual_diagnostics();
    assert_eq!(diagnostics.heterogeneous_frames_started, 1);
    assert_eq!(diagnostics.heterogeneous_frames_completed, 1);
    assert_eq!(diagnostics.heterogeneous_terminal_failures, 0);
    assert!(diagnostics.heterogeneous_upload_bytes > 0);
    assert!(diagnostics.heterogeneous_readback_bytes > 0);
    assert_eq!(
        diagnostics
            .last_heterogeneous_completion
            .expect("bounded completion evidence")
            .working_color_space,
        working_color_space
    );
}

#[test]
fn export_temporal_roi_preserves_source_sampling_and_refuses_target_relabel() {
    let sampling = mondrian_core::ImageSampling::new(
        mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
        [Rational::new(1, 2), Rational::new(2, 3)],
    )
    .unwrap();
    let pixels = vec![
        [0.0, 0.0, 0.0, 1.0],
        [0.125, 0.0, 0.0, 1.0],
        [0.25, 0.0, 0.0, 1.0],
        [0.375, 0.0, 0.0, 1.0],
        [0.0, 0.25, 0.0, 1.0],
        [0.5, 0.25, 0.125, 0.5],
        [0.75, 0.25, 0.25, 1.0],
        [1.0, 0.25, 0.0, 1.0],
        [0.0, 0.5, 0.0, 1.0],
        [0.25, 0.5, 0.0, 1.0],
        [0.5, 0.5, 0.0, 1.0],
        [0.75, 0.5, 0.0, 1.0],
    ];
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        sampling,
        alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
        width: 4,
        height: 3,
        data: pixels.clone(),
        color_space: test_working_color_space(),
    });
    let graph = compile_reference_effect_graph(&EffectRenderPlan {
        ops: vec![EffectRenderOp::TemporalFrameBlend {
            sample_offset: TimelineTime::new(1, 2).unwrap(),
            mix: 0.25,
        }],
    })
    .unwrap();
    let extent = EffectFrameExtent::new(4, 3);
    let request = |grid| {
        mondrian_effects::EffectTemporalExecutionRequest::new(
            19,
            mondrian_effects::EffectExecutionContinuity::Continuous,
            TimelineTime::ZERO,
            extent,
            grid,
            mondrian_effects::EffectPixelRoi::new(1, 1, 2, 1),
            ExecutionCancellationToken::new(),
        )
    };
    let demands =
        mondrian_effects::collect_temporal_frame_demands(&graph, &request(sampling)).unwrap();
    assert_eq!(demands.requests().len(), 2);
    let current = demands
        .requests()
        .iter()
        .find(|demand| demand.time() == TimelineTime::ZERO)
        .copied()
        .expect("finite blend demands the current source frame");
    let cancellation = ExecutionCancellationToken::new();
    let tile = export_temporal_tile(&frame, current, &cancellation).unwrap();
    assert_eq!(tile.sampling(), sampling);
    assert_eq!(
        tile.roi(),
        mondrian_effects::EffectPixelRoi::new(1, 1, 2, 1)
    );
    assert_eq!(
        tile.pixels(),
        &[[0.5, 0.25, 0.125, 0.5], [0.75, 0.25, 0.25, 1.0]]
    );
    let incompatible = mondrian_effects::collect_temporal_frame_demands(
        &graph,
        &request(mondrian_core::ImageSampling::UNIT_SQUARE),
    )
    .unwrap();
    let incompatible_current = incompatible
        .requests()
        .iter()
        .find(|demand| demand.time() == TimelineTime::ZERO)
        .copied()
        .expect("finite blend demands the current source frame");
    let error = export_temporal_tile(&frame, incompatible_current, &cancellation)
        .expect_err("source pixels must not acquire the target sampling label");
    assert!(error.contains("sampling"));
    assert_eq!(frame.rgba_f32().sampling, sampling);
    assert_eq!(frame.rgba_f32().data, pixels);

    let mut invalid = frame.rgba_f32().clone();
    let roi = current.input_roi().region();
    let offset = roi.y() as usize * invalid.width as usize + roi.x() as usize;
    invalid.data[offset][0] = f32::NAN;
    assert!(
        export_temporal_tile(&CpuColorFrame::working(invalid), current, &cancellation).is_err()
    );

    cancellation.cancel();
    let error = export_temporal_tile(&frame, current, &cancellation)
        .expect_err("a canceled source request cannot publish a tile");
    assert!(error.contains("canceled"));
}

#[test]
fn export_procedural_solid_heterogeneous_completion_matches_cpu_reference() {
    let generation = 76;
    let extent = EffectFrameExtent::new(4, 3);
    let frame_seed = 37;
    let color = mondrian_core::Color { r: 0.2, g: 0.4, b: 0.7, a: 0.75 };
    let graph = heterogeneous_tracer_graph(mondrian_effects::EffectType::BasicCorrection);
    let mut session = ExportVisualRenderSession::for_reference_generation(
        generation,
        service::ExportExecutionResourcePolicy::default(),
    );
    if session.gpu_output.ensure_ready().is_err() {
        eprintln!(
            "skipping Export procedural heterogeneous integration test: no GPU adapter available"
        );
        return;
    }
    let prepared_route = freeze_test_heterogeneous_route(
        &mut session,
        &graph,
        ExportHeterogeneousPlacement::SolidColor,
        extent,
    );
    session.route_contracts_sealed = true;
    session.composite_scratch.bind_effect_execution_generation(generation);
    let source = vec![[color.r, color.g, color.b, color.a]; 12];
    let expected = apply_compiled_effect_graph_rgba_f32(
        mondrian_effects::EffectFloatFrameView::new(
            mondrian_effects::EffectFrameExtent::new(extent.width(), extent.height()),
            mondrian_effects::EffectValueFormat::new(
                mondrian_effects::EffectWorkingPrecision::Float32,
                mondrian_effects::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &source,
        ),
        &graph,
        frame_seed,
    )
    .expect("complete procedural CPU reference");
    let route = PreparedExportHeterogeneousElement {
        element_index: 0,
        placement: ExportHeterogeneousPlacement::SolidColor,
        route: prepared_route,
        frame_seed,
    };

    let output = session
        .execute_heterogeneous_element(
            &route,
            HeterogeneousCpuPrefixSource::solid_color(
                extent,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                color,
            ),
            test_working_color_space(),
            &ExecutionCancellationToken::new(),
        )
        .expect("complete procedural Export heterogeneous route");
    assert_eq!(output.descriptor().width, extent.width());
    assert_eq!(output.descriptor().height, extent.height());
    for (actual, expected) in output.rgba_f32().data.iter().zip(expected.iter()) {
        for channel in 0..4 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= 2.0e-5,
                "channel {channel}: actual={} expected={}",
                actual[channel],
                expected[channel]
            );
        }
    }
    assert_eq!(
        session.visual_diagnostics().heterogeneous_frames_completed,
        1
    );
}

#[test]
fn export_procedural_solid_rejects_insufficient_source_grant_before_start() {
    let generation = 77;
    let extent = EffectFrameExtent::new(4, 3);
    let graph = heterogeneous_tracer_graph(mondrian_effects::EffectType::BasicCorrection);
    let mut session = ExportVisualRenderSession::for_reference_generation(
        generation,
        service::ExportExecutionResourcePolicy::default(),
    );
    let prepared_route = freeze_test_heterogeneous_route(
        &mut session,
        &graph,
        ExportHeterogeneousPlacement::SolidColor,
        extent,
    );
    session.route_contracts_sealed = true;
    session.resource_policy.effect_working_bytes = 1;
    let route = PreparedExportHeterogeneousElement {
        element_index: 0,
        placement: ExportHeterogeneousPlacement::SolidColor,
        route: prepared_route,
        frame_seed: 41,
    };

    let error = session
        .execute_heterogeneous_element(
            &route,
            HeterogeneousCpuPrefixSource::solid_color(
                extent,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                mondrian_core::Color { r: 0.2, g: 0.4, b: 0.7, a: 1.0 },
            ),
            test_working_color_space(),
            &ExecutionCancellationToken::new(),
        )
        .expect_err("procedural source allocation must remain inside its attempt grant");
    assert!(matches!(
        error,
        ExportHeterogeneousEffectError::ProceduralSourceGrantExceeded { limit: 1, .. }
    ));
    assert_eq!(session.visual_diagnostics().heterogeneous_frames_started, 0);
}

struct FakeExecutor {
    calls: Arc<AtomicUsize>,
    delay_ms: u64,
}

impl ExportExecutor for FakeExecutor {
    fn execute(
        &self,
        job: &RenderJob,
        cancel: &ExecutionCancellationToken,
        execution_gate: &service::ExportExecutionGate,
        report: &mut dyn FnMut(ExportProgress),
        _report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
        _report_owner: &mut dyn FnMut(ExportExecutionOwnerEvent),
    ) -> JobExecutionResult {
        self.calls.fetch_add(1, Ordering::Relaxed);
        report(ExportProgress::encoding(0.2));

        let step = 20u64;
        let mut elapsed = 0u64;
        while elapsed < self.delay_ms {
            if !execution_gate.wait_at_boundary(ExportProgressPhase::Encoding, cancel) {
                return JobExecutionResult::Cancelled;
            }
            std::thread::sleep(Duration::from_millis(step));
            elapsed += step;
        }

        report(ExportProgress::rendering(0.95, 1_000, 1_000));
        if execution_gate.wait_at_boundary(ExportProgressPhase::Publishing, cancel) {
            JobExecutionResult::Published(DurableExportPublication::synthetic(
                &job.config.output_path,
            ))
        } else {
            JobExecutionResult::Cancelled
        }
    }
}

struct DiagnosticExecutor {
    diagnostics: ExportJobDiagnostics,
}

impl ExportExecutor for DiagnosticExecutor {
    fn execute(
        &self,
        job: &RenderJob,
        cancel: &ExecutionCancellationToken,
        execution_gate: &service::ExportExecutionGate,
        report: &mut dyn FnMut(ExportProgress),
        report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
        _report_owner: &mut dyn FnMut(ExportExecutionOwnerEvent),
    ) -> JobExecutionResult {
        if !execution_gate.wait_at_boundary(ExportProgressPhase::Rendering, cancel) {
            return JobExecutionResult::Cancelled;
        }
        report(ExportProgress::rendering(0.5, 1, 1));
        report_diagnostics(self.diagnostics.clone());
        if execution_gate.wait_at_boundary(ExportProgressPhase::Publishing, cancel) {
            JobExecutionResult::Published(DurableExportPublication::synthetic(
                &job.config.output_path,
            ))
        } else {
            JobExecutionResult::Cancelled
        }
    }
}

type ResourcePolicyObservation = (
    service::ExportExecutionResourcePolicy,
    service::ExportExecutionResourcePolicy,
);

struct ResourcePolicyProbeExecutor {
    calls: AtomicUsize,
    observations: Arc<StdMutex<Vec<ResourcePolicyObservation>>>,
    first_started: Arc<Barrier>,
    first_continue: Arc<Barrier>,
}

impl ExportExecutor for ResourcePolicyProbeExecutor {
    fn execute(
        &self,
        job: &RenderJob,
        cancel: &ExecutionCancellationToken,
        execution_gate: &service::ExportExecutionGate,
        _report: &mut dyn FnMut(ExportProgress),
        _report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
        _report_owner: &mut dyn FnMut(ExportExecutionOwnerEvent),
    ) -> JobExecutionResult {
        let call = self.calls.fetch_add(1, Ordering::Relaxed);
        let before = execution_gate.resource_policy();
        if call == 0 {
            self.first_started.wait();
            self.first_continue.wait();
        }
        let after = execution_gate.resource_policy();
        self.observations
            .lock()
            .expect("resource-policy observations")
            .push((before, after));
        if execution_gate.wait_at_boundary(ExportProgressPhase::Publishing, cancel) {
            JobExecutionResult::Published(DurableExportPublication::synthetic(
                &job.config.output_path,
            ))
        } else {
            JobExecutionResult::Cancelled
        }
    }
}

fn dummy_config(output_name: &str) -> ExportConfig {
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    // Queue tests exercise admission itself. Leave the attachment absent so
    // the AAC preset freezes exact root/nested audio Programs, including
    // ProvenSilent root evidence, from the same delivery configuration.
    timeline.prepared_execution = None;
    ExportConfig {
        preset: crate::preset::ExportPreset::h264_aac_sdr_1080p(),
        timeline: Box::new(timeline),
        output_path: PathBuf::from(output_name),
        output_policy: ExportOutputPolicy::CreateNew,
        smart_render: crate::preset::ExportSmartRenderPolicy::Automatic,
        broadcast_qc: None,
        regulatory_pse: None,
        frozen_ancillary: None,
        approved_bmx: None,
    }
}

#[test]
fn ffmpeg_executor_publishes_png_sequence_only_after_manifest_validation() {
    if !ffmpeg_is_available_for_test() {
        eprintln!("skipping PNG sequence integration test: FFmpeg unavailable");
        return;
    }
    let directory = tempfile::tempdir().expect("temporary export parent");
    let output = directory.path().join("sequence.pngseq");
    let mut config = dummy_config(&output.to_string_lossy());
    config.preset = crate::preset::ExportPreset::png_sequence();
    config.preset.resolution = Some(crate::preset::Resolution { width: 16, height: 16 });
    refresh_test_execution_snapshot(&mut config.timeline, false);
    let job = RenderJob::new(config);
    let result = FfmpegExportExecutor.execute(
        &job,
        &ExecutionCancellationToken::new(),
        &open_execution_gate(),
        &mut |_| {},
        &mut |_| {},
        &mut |_| {},
    );

    assert!(matches!(result, JobExecutionResult::Published(_)));
    assert!(output.join(crate::image_sequence::MANIFEST_FILE_NAME).is_file());
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(output.join(crate::image_sequence::MANIFEST_FILE_NAME))
            .expect("read published manifest"),
    )
    .expect("parse published manifest");
    assert_eq!(manifest["frame_count"], 1);
    assert!(output
        .join(crate::image_sequence::frame_file_name(
            0,
            crate::preset::ImageSequenceFormat::Png8,
        ))
        .is_file());
}

#[test]
fn opaque_cpu_delivery_preserves_associated_light_in_working_space() {
    use mondrian_core::ColorFrameAlpha;
    let cancellation = ExecutionCancellationToken::new();
    for (alpha, source, expected) in [
        (
            ColorFrameAlpha::StraightCoverage,
            [-2., 4., 0.5, 0.5],
            [-1., 2., 0.25, 1.],
        ),
        (
            ColorFrameAlpha::PremultipliedFloat,
            [-1., 2., 0.25, 0.],
            [-1., 2., 0.25, 1.],
        ),
    ] {
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            width: 1,
            height: 1,
            alpha,
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            color_space: WorkingColorSpace::LinearRec709,
            data: vec![source],
        });
        let opaque = flatten_cpu_delivery_frame(frame, &cancellation).unwrap();
        assert_eq!(opaque.descriptor().alpha, ColorFrameAlpha::Opaque);
        assert_eq!(opaque.rgba_f32().data, [expected]);
    }
}

#[test]
#[ignore = "requires a real GPU output backend"]
fn associated_hdr_float_delivery_preserves_the_gpu_output_contract() {
    mondrian_core::ensure_mondrian_default_ocio_loaded().expect("production OCIO");
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        width: 2,
        height: 2,
        alpha: ColorFrameAlpha::PremultipliedFloat,
        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
        color_space: WorkingColorSpace::LinearRec709,
        data: vec![
            [-1., 2., 0.5, 0.],
            [2., 0.25, -1., 0.5],
            [-2., 4., 1., 0.25],
            [4., 2., 0.5, 1.],
        ],
    });
    let delivery = ExportDeliveryPixelContract {
        frame: ExportFrameContract::FloatMasterRgba32,
        legalizer: SignalLegalizer::Off,
        associated_alpha: true,
    };
    let boundary = ProgramOutputBoundary::export(
        ColorSpace::LinearRec2020,
        false,
        ColorEngine::mondrian_standard(),
    )
    .with_linear_association_preserved();
    assert!(ProgramOutputModule::gpu_accepts_input_alpha(
        frame.descriptor(),
        &boundary,
        mondrian_renderer::ColorFrameEncoding::EncodedFloat,
    ));
    let expected = cpu_output_boundary_float(
        &frame,
        &boundary,
        &mut mondrian_renderer::RenderCpuColorExecutionSession::new(2),
    )
    .unwrap();
    let expected = delivery
        .pack_float(
            bytemuck::cast_slice(&expected.frame.rgba_f32().data),
            expected.frame.descriptor().alpha,
        )
        .unwrap();
    let actual = ExportGpuExecutionRuntime::default()
        .execute(
            &frame,
            &boundary,
            delivery,
            &ExecutionCancellationToken::new(),
        )
        .unwrap();
    assert_eq!(actual.stage_diagnostics.gpu_color_stages, 1);
    assert_eq!(actual.stage_diagnostics.upload_stages, 1);
    assert_eq!(actual.stage_diagnostics.readback_stages, 1);
    assert_eq!(actual.pipe_bytes.len(), expected.len());
    for (i, (actual, expected)) in
        actual.pipe_bytes.chunks_exact(4).zip(expected.chunks_exact(4)).enumerate()
    {
        let actual = f32::from_le_bytes(actual.try_into().unwrap());
        let expected = f32::from_le_bytes(expected.try_into().unwrap());
        if i >= 12 {
            assert_eq!(actual.to_bits(), expected.to_bits(), "alpha sample {i}");
        } else {
            assert!(
                (actual - expected).abs() < 2e-5,
                "RGB sample {i}: {actual} != {expected}"
            );
        }
    }
}

#[test]
fn executor_publishes_every_high_precision_image_master_after_exact_validation() {
    if !ffmpeg_is_available_for_test() {
        eprintln!("skipping high-precision image-master test: FFmpeg unavailable");
        return;
    }
    let cases = [
        crate::preset::ExportPreset::png16_sequence(),
        crate::preset::ExportPreset::open_exr_half_sequence(),
        crate::preset::ExportPreset::open_exr_float_sequence(),
        crate::preset::ExportPreset::dpx16_sequence(),
        crate::preset::ExportPreset::tiff16_sequence(),
        crate::preset::ExportPreset::tiff_float_sequence(),
    ];
    let parent = tempfile::tempdir().expect("temporary export parent");

    for mut preset in cases {
        let format = preset.image_sequence_format().expect("image representation");
        let output = parent.path().join(format!("{:?}.sequence", format));
        let mut config = dummy_config(&output.to_string_lossy());
        preset.resolution = Some(crate::preset::Resolution { width: 16, height: 16 });
        config.preset = preset;
        refresh_test_execution_snapshot(&mut config.timeline, false);
        let job = RenderJob::new(config);
        let result = FfmpegExportExecutor.execute(
            &job,
            &ExecutionCancellationToken::new(),
            &open_execution_gate(),
            &mut |_| {},
            &mut |_| {},
            &mut |_| {},
        );

        assert!(
            matches!(result, JobExecutionResult::Published(_)),
            "{format:?} failed: {result:?}"
        );
        let manifest: serde_json::Value = serde_json::from_slice(
            &std::fs::read(output.join(crate::image_sequence::MANIFEST_FILE_NAME))
                .expect("read published manifest"),
        )
        .expect("parse published manifest");
        assert_eq!(manifest["schema_version"], 3);
        let expected_association = if job.config.preset.alpha_mode != ExportAlphaMode::Preserve {
            "opaque"
        } else if matches!(
            format,
            crate::preset::ImageSequenceFormat::OpenExrHalf
                | crate::preset::ImageSequenceFormat::OpenExrFloat
        ) {
            "premultiplied"
        } else {
            "straight"
        };
        assert_eq!(manifest["alpha_association"], expected_association);
        assert_eq!(manifest["frame_count"], 1);
        assert!(manifest["frame_contract"].is_string());
        assert!(manifest["output_pixel_format"].is_string());
        assert!(output.join(crate::image_sequence::frame_file_name(0, format)).is_file());
    }
}

#[test]
fn single_program_stem_rejects_an_exhausted_runtime_grant() {
    let directory = tempfile::tempdir().expect("temporary export parent");
    let output = directory.path().join("single.wavstems");
    let mut config = dummy_config(&output.to_string_lossy());
    config.preset = crate::preset::ExportPreset::audio_stems_pcm24();
    assert_eq!(config.timeline.sequence.audio_program.outputs.len(), 1);

    let queue = RenderQueue::new();
    let mut policy = service::ExportExecutionResourcePolicy::default();
    policy.audio_runtime_grant.max_runtime_occurrences = 0;
    queue.set_resource_policy(policy);
    let id = queue.enqueue(RenderJob::new(config)).expect("queue stem export");
    assert!(wait_until(10_000, || queue
        .list_jobs()
        .iter()
        .any(|job| job.id == id && job.status.is_terminal())));
    let result = queue.list_jobs().into_iter().find(|job| job.id == id).unwrap();
    assert!(
        matches!(&result.status, JobStatus::Failed(failure)
            if failure.detail.contains("audio runtime RuntimeOccurrences")
                && failure.detail.contains("grant is 0")),
        "{:?}",
        result.status
    );
    let shutdown = queue.shutdown_and_wait(Duration::from_secs(2));
    assert!(shutdown.all_resources_released(), "{shutdown:?}");
    assert!(!output.exists());
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
fn queue_publishes_all_program_outputs_with_one_resident_stem_runtime() {
    if !ffmpeg_is_available_for_test() {
        eprintln!("skipping audio-stem integration test: FFmpeg unavailable");
        return;
    }
    let directory = tempfile::tempdir().expect("temporary export parent");
    let output = directory.path().join("programs.wavstems");
    let mut config = dummy_config(&output.to_string_lossy());
    config.preset = crate::preset::ExportPreset::audio_stems_pcm24();
    let alternate_output = mondrian_core::ProgramOutputId::new();
    config.timeline.sequence.audio_program.outputs.push(
        mondrian_timeline::audio::AudioProgramOutput {
            id: alternate_output,
            name: "Dialogue & Effects".to_owned(),
            main_source: mondrian_timeline::audio::ProgramOutputMainSource::RoutedInputs,
            strip: mondrian_timeline::audio::AudioChannelStrip::default(),
        },
    );
    refresh_test_execution_snapshot_with_audio_selection(
        &mut config.timeline,
        crate::preset::ExportAudioProgramSelection::All,
    );
    let expected_ids = config
        .timeline
        .sequence
        .audio_program
        .outputs
        .iter()
        .map(|output| output.id)
        .collect::<Vec<_>>();
    let queue = RenderQueue::new();
    let mut policy = service::ExportExecutionResourcePolicy::default();
    // Each Output is one root Program. Both together cannot be admitted.
    policy.audio_runtime_grant.max_runtime_occurrences = 1;
    queue.set_resource_policy(policy);
    let id = queue.enqueue(RenderJob::new(config)).expect("admit stem export");
    assert!(wait_until(10_000, || queue
        .list_jobs()
        .iter()
        .any(|job| job.id == id && job.status.is_terminal())));
    let jobs = queue.list_jobs();
    let job = jobs.iter().find(|job| job.id == id).unwrap();
    assert!(
        matches!(job.status, JobStatus::Completed),
        "{:?}",
        job.status
    );
    let manifest_path = output.join(crate::audio_stems::AUDIO_STEM_MANIFEST_FILE_NAME);
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&manifest_path).expect("read published stem manifest"),
    )
    .expect("parse published stem manifest");
    let stems = manifest["stems"].as_array().expect("stem manifest entries");
    assert_eq!(stems.len(), expected_ids.len());
    for (index, output_id) in expected_ids.into_iter().enumerate() {
        let path = output.join(crate::audio_stems::stem_file_name(index, output_id));
        assert!(path.is_file(), "{}", path.display());
        let probe = crate::validator::probe_export_output(&path).expect("probe published stem");
        assert_eq!(
            probe.audio.and_then(|audio| audio.codec_name),
            Some("pcm_s24le".to_owned())
        );
    }
}

#[test]
fn audio_stem_block_interleave_reuses_bounded_decode_windows_across_outputs() {
    if !ffmpeg_is_available_for_test() {
        eprintln!("skipping audio-stem decode-sharing test: FFmpeg unavailable");
        return;
    }
    let directory = tempfile::tempdir().expect("temporary stem source parent");
    let source_path = directory.path().join("twenty-one-seconds.wav");
    let sample_rate = 48_000_u32;
    let sample_frames = usize::try_from(sample_rate).expect("sample rate") * 21;
    let data_bytes = u32::try_from(sample_frames * 2 * 4).expect("short WAV payload");
    let mut wave =
        BufWriter::new(std::fs::File::create(&source_path).expect("create test float WAV source"));
    wave.write_all(b"RIFF").expect("write RIFF tag");
    wave.write_all(&(36_u32 + data_bytes).to_le_bytes()).expect("write RIFF extent");
    wave.write_all(b"WAVEfmt ").expect("write WAVE/fmt tags");
    wave.write_all(&16_u32.to_le_bytes()).expect("write fmt size");
    wave.write_all(&3_u16.to_le_bytes()).expect("write IEEE-float format");
    wave.write_all(&2_u16.to_le_bytes()).expect("write channel count");
    wave.write_all(&sample_rate.to_le_bytes()).expect("write sample rate");
    wave.write_all(&(sample_rate * 8).to_le_bytes()).expect("write byte rate");
    wave.write_all(&8_u16.to_le_bytes()).expect("write block align");
    wave.write_all(&32_u16.to_le_bytes()).expect("write bit depth");
    wave.write_all(b"data").expect("write data tag");
    wave.write_all(&data_bytes.to_le_bytes()).expect("write data extent");
    let silence = vec![0_u8; 64 * 1024];
    let mut remaining = usize::try_from(data_bytes).expect("payload usize");
    while remaining > 0 {
        let count = remaining.min(silence.len());
        wave.write_all(&silence[..count]).expect("write PCM payload");
        remaining -= count;
    }
    wave.flush().expect("flush float WAV source");
    drop(wave);

    let asset_id = AssetId::new();
    let component_id = AudioSourceComponentId::primary();
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    timeline.sequence.settings.audio_sample_rate = sample_rate;
    let time_base = timeline.sequence.time_base();
    let track_id = timeline.sequence.audio_tracks[0].id;
    timeline
        .sequence
        .add_media_audio_clip(
            track_id,
            Clip::new(asset_id, TimelineTime::ZERO, tt(525, time_base))
                .expect("21-second audio Clip"),
            component_id,
        )
        .expect("add media audio Clip");
    let alternate_output = mondrian_core::ProgramOutputId::new();
    timeline
        .sequence
        .audio_program
        .outputs
        .push(mondrian_timeline::audio::AudioProgramOutput {
            id: alternate_output,
            name: "Shared Decode Stem".to_owned(),
            main_source: mondrian_timeline::audio::ProgramOutputMainSource::RoutedInputs,
            strip: mondrian_timeline::audio::AudioChannelStrip::default(),
        });
    timeline
        .sequence
        .audio_program
        .routes
        .push(mondrian_timeline::audio::AudioRoute::new(
            mondrian_timeline::audio::AudioRouteSource::Track {
                track_id,
                port: mondrian_timeline::audio::AudioChannelStripOutputPort::PostMute,
            },
            mondrian_timeline::audio::AudioRouteDestination::Output(alternate_output),
        ));
    let fingerprint = MediaFileFingerprint::capture(&source_path);
    let mut dependency =
        test_media_dependency(source_path, None, AssetMediaInterpretation::default(), None);
    dependency.audio_components.insert(
        component_id,
        mondrian_media::AudioSourceSelection::new(
            0,
            mondrian_media::info::ChannelLayout::Stereo,
            fingerprint,
        ),
    );
    timeline.media.insert(asset_id, dependency);
    refresh_test_execution_snapshot_with_audio_selection(
        &mut timeline,
        crate::preset::ExportAudioProgramSelection::All,
    );
    let delivery = crate::delivery::resolve_export_delivery(
        &crate::preset::ExportPreset::audio_stems_pcm24(),
        &timeline.sequence.settings,
        &timeline.color_environment,
    )
    .expect("resolve stem delivery");
    let range = compute_timeline_render_range_for_delivery(&timeline, &delivery)
        .expect("resolve stem range");
    let prepared_audio = timeline
        .prepared_execution()
        .and_then(|execution| execution.audio())
        .expect("prepared all-output audio closure");
    assert_eq!(prepared_audio.output_count(), 2);

    let mut events = Vec::new();
    let (diagnostics, closure) = {
        let mut report_owner = |event| events.push(event);
        let mut owner = ExportAudioSourceOwner::new(
            // Two retained windows cover the current/next boundary while the
            // 21-second source still exceeds the complete cache working set.
            AudioSourceCacheConfig::new(2, 8 * 1024 * 1024, 1),
            &mut report_owner,
        );
        let rendered = render_audio_stems_to_pcm_f32(
            &timeline,
            prepared_audio,
            range,
            sample_rate,
            AudioChannelLayout::Stereo,
            &mut owner,
            &ExecutionCancellationToken::new(),
            &open_execution_gate(),
            &mut |_| {},
        )
        .expect("render interleaved stem PCM");
        assert_eq!(rendered.len(), 2);
        let cache = owner.cache(sample_rate).expect("inspect shared job cache");
        let diagnostics = cache.diagnostics();
        drop(cache);
        drop(rendered);
        let closure = owner
            .shutdown_until(Instant::now() + Duration::from_secs(2))
            .expect("close used stem owner");
        (diagnostics, closure)
    };

    assert!(diagnostics.hits > 0, "{diagnostics:?}");
    assert!(
            diagnostics.decode_successes <= 4,
            "21 seconds span three ten-second windows; two outputs must not decode each window independently: {diagnostics:?}"
        );
    assert!(closure.all_resources_released(), "{closure:?}");
    assert_eq!(
        events.last(),
        Some(&ExportExecutionOwnerEvent::AudioSourceClosed { all_resources_released: true })
    );
}

#[test]
fn ffmpeg_executor_publishes_probe_qualified_h264_media() {
    if !ffmpeg_is_available_for_test() {
        eprintln!("skipping H.264 integration test: FFmpeg unavailable");
        return;
    }
    let directory = tempfile::tempdir().expect("temporary export parent");
    let output = directory.path().join("qualified.mp4");
    let mut config = dummy_config(&output.to_string_lossy());
    config.preset.resolution = Some(crate::preset::Resolution { width: 256, height: 256 });
    refresh_test_execution_snapshot(&mut config.timeline, true);
    let job = RenderJob::new(config);
    let mut latest_diagnostics = None;
    let result = FfmpegExportExecutor.execute(
        &job,
        &ExecutionCancellationToken::new(),
        &open_execution_gate(),
        &mut |_| {},
        &mut |diagnostics| latest_diagnostics = Some(diagnostics),
        &mut |_| {},
    );

    assert!(
        matches!(result, JobExecutionResult::Published(_)),
        "{result:?}"
    );
    assert!(output.is_file());
    let analysis = latest_diagnostics
        .and_then(|diagnostics| diagnostics.audio)
        .expect("Program audio analysis evidence");
    assert_eq!(analysis.integrated_lufs, None);
    assert_eq!(analysis.true_peak_dbtp, None);
    assert!(analysis.sample_frames > 0);
}

#[test]
fn ffmpeg_export_freezes_and_reports_broadcast_qc_before_publication() {
    if !ffmpeg_is_available_for_test() {
        eprintln!("skipping broadcast QC export integration test: FFmpeg unavailable");
        return;
    }
    let directory = tempfile::tempdir().expect("temporary broadcast QC parent");
    let output = directory.path().join("broadcast-qc.mp4");
    let mut config = dummy_config(&output.to_string_lossy());
    config.preset.resolution = Some(crate::preset::Resolution { width: 256, height: 256 });
    let profile = mondrian_broadcast::BroadcastQcProfile {
        id: "test-broadcaster".to_owned(),
        edition: "2026-01".to_owned(),
        source_sha256: [9; 32],
        signal_color_space: ColorSpace::Rec709,
        observation_tap:
            mondrian_broadcast::BroadcastQcObservationTap::DeliveryPictureAfterLegalizer,
        active_picture: mondrian_broadcast::QcActivePicture::full(256, 256),
        rules: vec![mondrian_broadcast::BroadcastQcRule::Black {
            rule_id: "black-program".to_owned(),
            maximum_encoded_luma: 0.01,
            minimum_coverage_ppm: 1_000_000,
            minimum_frames: 1,
            severity: mondrian_broadcast::BroadcastQcSeverity::Warn,
        }],
        maximum_retained_findings: 8,
        require_regulatory_flash_analysis: false,
        require_encoded_artifact_revalidation: false,
    };
    config.broadcast_qc = Some(profile.clone());
    refresh_test_execution_snapshot(&mut config.timeline, true);
    let job = RenderJob::new(config);
    let mut latest_diagnostics = None;
    let result = FfmpegExportExecutor.execute(
        &job,
        &ExecutionCancellationToken::new(),
        &open_execution_gate(),
        &mut |_| {},
        &mut |diagnostics| latest_diagnostics = Some(diagnostics),
        &mut |_| {},
    );

    assert!(
        matches!(result, JobExecutionResult::Published(_)),
        "{result:?}"
    );
    let diagnostics = latest_diagnostics.expect("both observations retained");
    let final_artifact = diagnostics.broadcast_artifact_qc.expect("independent encoded rescan");
    assert!(final_artifact.artifact.verify_evidence());
    assert!(final_artifact.artifact.scan.complete);
    assert!(final_artifact.decoder_cleanup.all_resources_released());
    assert!(final_artifact.artifact.artifact_bytes > 0);
    let report = diagnostics.broadcast_qc.expect("broadcast QC report");
    assert!(report.complete);
    assert_eq!(report.profile_id, "test-broadcaster");
    assert_eq!(report.verdict, mondrian_broadcast::BroadcastQcVerdict::Warn);
    assert!(report.findings.iter().any(|finding| {
        finding.kind == mondrian_broadcast::BroadcastQcFindingKind::BlackSegment
    }));

    let blocked_output = directory.path().join("broadcast-qc-blocked.mp4");
    let mut blocked_config = dummy_config(&blocked_output.to_string_lossy());
    blocked_config.preset.resolution = Some(crate::preset::Resolution { width: 256, height: 256 });
    let mut blocking_profile = profile;
    if let mondrian_broadcast::BroadcastQcRule::Black { severity, .. } =
        &mut blocking_profile.rules[0]
    {
        *severity = mondrian_broadcast::BroadcastQcSeverity::Fail;
    }
    blocked_config.broadcast_qc = Some(blocking_profile);
    refresh_test_execution_snapshot(&mut blocked_config.timeline, true);
    let blocked_job = RenderJob::new(blocked_config);
    let mut blocked_diagnostics = None;
    let blocked = FfmpegExportExecutor.execute(
        &blocked_job,
        &ExecutionCancellationToken::new(),
        &open_execution_gate(),
        &mut |_| {},
        &mut |diagnostics| blocked_diagnostics = Some(diagnostics),
        &mut |_| {},
    );
    assert!(
        matches!(blocked, JobExecutionResult::Failed(_)),
        "{blocked:?}"
    );
    assert!(
        !blocked_output.exists(),
        "fatal QC must not publish the deliverable"
    );
    assert_eq!(
        blocked_diagnostics
            .and_then(|diagnostics| diagnostics.broadcast_qc)
            .map(|report| report.verdict),
        Some(mondrian_broadcast::BroadcastQcVerdict::Fail)
    );
}

#[test]
fn ffmpeg_executor_publishes_each_professional_mezzanine_family() {
    if !ffmpeg_is_available_for_test() {
        eprintln!("skipping professional mezzanine integration test: FFmpeg unavailable");
        return;
    }
    let directory = tempfile::tempdir().expect("temporary mezzanine export parent");
    let cases = [
        (
            crate::preset::ExportPreset::dnxhr_hqx_intermediate(),
            "dnxhr-hqx.mov",
            Some(crate::preset::Resolution { width: 256, height: 128 }),
            "dnxhd",
        ),
        (
            crate::preset::ExportPreset::avc_intra_100_intermediate(),
            "avc-intra-100.mxf",
            None,
            "h264",
        ),
        (
            crate::preset::ExportPreset::uncompressed_v210_master(),
            "uncompressed-v210.mov",
            Some(crate::preset::Resolution { width: 256, height: 128 }),
            "v210",
        ),
        (
            crate::preset::ExportPreset::uncompressed_r210_master(),
            "uncompressed-r210.mov",
            Some(crate::preset::Resolution { width: 256, height: 128 }),
            "r210",
        ),
    ];

    for (mut preset, output_name, test_resolution, expected_codec) in cases {
        if let Some(resolution) = test_resolution {
            preset.resolution = Some(resolution);
        }
        let output = directory.path().join(output_name);
        let mut config = dummy_config(&output.to_string_lossy());
        config.preset = preset;
        refresh_test_execution_snapshot(&mut config.timeline, true);
        let job = RenderJob::new(config);
        let result = FfmpegExportExecutor.execute(
            &job,
            &ExecutionCancellationToken::new(),
            &open_execution_gate(),
            &mut |_| {},
            &mut |_| {},
            &mut |_| {},
        );

        assert!(
            matches!(result, JobExecutionResult::Published(_)),
            "{output_name} failed: {result:?}"
        );
        let probe = crate::validator::probe_export_output(&output)
            .unwrap_or_else(|error| panic!("probe {output_name}: {error}"));
        assert_eq!(
            probe.video.and_then(|video| video.codec_name),
            Some(expected_codec.to_owned())
        );
    }
}

#[test]
fn ffmpeg_executor_smart_renders_full_identity_video_with_packet_proof() {
    // Keep production rejection events in libtest's captured output. A
    // successful pixel fallback must not obscure why this packet-proof
    // regression failed; the subscriber is local to this test thread.
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_test_writer()
        .without_time()
        .with_ansi(false)
        .finish();
    let _trace = tracing::subscriber::set_default(subscriber);
    if !ffmpeg_is_available_for_test() {
        eprintln!("skipping Smart Render integration test: FFmpeg unavailable");
        return;
    }
    let directory = tempfile::tempdir().expect("temporary Smart Render parent");
    let source = directory.path().join("source.mp4");
    let output = directory.path().join("smart-rendered.mp4");
    let mut make_source =
        mondrian_media::ffmpeg_command().expect("admit Smart Render fixture command");
    let generated = make_source
            .arg("-y")
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-f")
            .arg("lavfi")
            .arg("-i")
            .arg("testsrc2=size=32x32:rate=25:duration=1")
            .arg("-an")
            .arg("-c:v")
            .arg("libx264")
            .arg("-profile:v")
            .arg("high")
            .arg("-pix_fmt")
            .arg("yuv420p")
            .arg("-x264-params")
            .arg("keyint=50:min-keyint=50:bframes=3:scenecut=0:open-gop=0:colorprim=bt709:transfer=bt709:colormatrix=bt709")
            .arg("-color_range")
            .arg("tv")
            .arg("-color_primaries")
            .arg("bt709")
            .arg("-color_trc")
            .arg("bt709")
            .arg("-colorspace")
            .arg("bt709")
            .arg(&source)
            .output()
            .expect("run Smart Render source encoder");
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let probe = mondrian_media::probe_media_info(&source).expect("probe Smart Render source");
    let stream = probe.primary_video().expect("source video stream").clone();
    assert_eq!(stream.total_frames, Some(25));
    let source_duration = stream.duration.expect("source stream duration");
    let duration_nanos = i64::try_from(source_duration.as_nanos()).expect("short duration");
    let source_range = TimelineTimeRange::new(
        TimelineTime::ZERO,
        TimelineTime::new(duration_nanos, 1_000_000_000).expect("exact duration"),
    )
    .expect("source range");
    assert_eq!(
        source_range.duration,
        TimelineTime::new(1, 1).expect("one second")
    );

    let asset_id = AssetId::new();
    let mut sequence = Sequence::new("Smart Render identity");
    sequence.settings.resolution = Resolution { width: 32, height: 32 };
    sequence.settings.frame_rate = Rational::FPS_25;
    sequence.settings.color.input.auto_tone_map_media = false;
    sequence.in_point = Some(TimelineTime::ZERO);
    sequence.out_point = Some(TimelineTime::new(24, 25).expect("last source frame"));
    sequence.video_tracks[0]
        .add_clip(
            Clip::new(asset_id, TimelineTime::ZERO, source_range.duration)
                .expect("identity source Clip"),
        )
        .expect("add identity source Clip");
    let fingerprint = MediaFileFingerprint::capture(&source);
    assert!(fingerprint.authorizes_reuse());
    let dependency = crate::preset::ExportMediaDependency {
        path: source.clone(),
        source_fingerprint: fingerprint,
        source_container: probe.container.clone(),
        source_video_stream: Some(stream.clone()),
        video_stream_index: Some(stream.index),
        picture_source_extent: Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
            source_range,
        )),
        source_resolution: Some(Resolution { width: stream.width, height: stream.height }),
        picture: Some(stream.picture),
        audio_components: HashMap::new(),
        interpretation: AssetMediaInterpretation::default(),
        color_diagnostic: Some(mondrian_media::VideoColorDiagnostic::from_stream(&stream)),
    };
    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        media: HashMap::from([(asset_id, dependency)]),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };
    refresh_test_execution_snapshot(&mut timeline, true);
    let mut preset = crate::preset::ExportPreset::h264_aac_sdr_1080p();
    preset.resolution = None;
    preset.color_target = crate::preset::ExportColorTarget::Colorimetric(ColorSpace::Rec709);
    let job = RenderJob::new(ExportConfig {
        preset,
        timeline: Box::new(timeline),
        output_path: output.clone(),
        output_policy: ExportOutputPolicy::CreateNew,
        smart_render: crate::preset::ExportSmartRenderPolicy::Automatic,
        broadcast_qc: None,
        regulatory_pse: None,
        frozen_ancillary: None,
        approved_bmx: None,
    });
    let delivery = crate::delivery::resolve_export_delivery(
        &job.config.preset,
        &job.config.timeline.sequence.settings,
        &job.config.timeline.color_environment,
    )
    .expect("delivery");
    assert!(crate::smart_render::qualify_smart_render(
        &job.config,
        &job.config.timeline,
        &delivery,
        source_range,
        25
    )
    .is_ok());
    let mut corrected = job.config.timeline.as_ref().clone();
    corrected.media.get_mut(&asset_id).expect("source").interpretation.matrix =
        mondrian_core::timeline_data::MediaMatrixInterpretation::Override {
            matrix: mondrian_core::timeline_data::MediaYuvMatrix::Bt709,
        };
    assert_eq!(
        crate::smart_render::qualify_smart_render(
            &job.config,
            &corrected,
            &delivery,
            source_range,
            25
        ),
        Err(crate::smart_render::SmartRenderBlocker::SignalMismatch)
    );
    let corrected_source = corrected.media.get_mut(&asset_id).expect("source");
    corrected_source.interpretation.matrix =
        mondrian_core::timeline_data::MediaMatrixInterpretation::Auto;
    corrected_source
        .source_video_stream
        .as_mut()
        .expect("stream")
        .color_metadata
        .as_mut()
        .expect("CICP")
        .matrix = exact_test_cicp_tag(TestCicpTagKind::Matrix, "smpte170m");
    assert_eq!(
        crate::smart_render::qualify_smart_render(
            &job.config,
            &corrected,
            &delivery,
            source_range,
            25
        ),
        Err(crate::smart_render::SmartRenderBlocker::SignalMismatch)
    );
    let mut latest_diagnostics = None;
    let result = FfmpegExportExecutor.execute(
        &job,
        &ExecutionCancellationToken::new(),
        &open_execution_gate(),
        &mut |_| {},
        &mut |diagnostics| latest_diagnostics = Some(diagnostics),
        &mut |_| {},
    );

    assert!(
        matches!(result, JobExecutionResult::Published(_)),
        "{result:?}"
    );
    let evidence = latest_diagnostics
        .and_then(|diagnostics| diagnostics.smart_render)
        .expect("Smart Render evidence");
    assert_eq!(evidence.source_asset_id, asset_id);
    assert!(evidence.packet_identity_verified);
    assert!(evidence.packet_count > 0);
    assert!(evidence.payload_bytes > 0);
    let source_identity =
        mondrian_media::capture_video_packet_identity(&source, Some(stream.index))
            .expect("source packet identity");
    let output_identity = mondrian_media::capture_video_packet_identity(&output, None)
        .expect("output packet identity");
    assert_eq!(source_identity.packet_count, output_identity.packet_count);
    assert_eq!(source_identity.payload_bytes, output_identity.payload_bytes);
    assert_eq!(
        source_identity.payload_digest,
        output_identity.payload_digest
    );
}

fn test_delivery_contract(
    bit_depth: DeliveryBitDepth,
    video_range: VideoRange,
    chroma_sampling: ExportChromaSampling,
    pixel_format: &'static str,
) -> ResolvedExportDeliveryContract {
    ResolvedExportDeliveryContract {
        artifact: ResolvedExportArtifactEncoding::MediaFile {
            container: Container::Mp4,
            video: VideoCodecConfig::H264 {
                profile: crate::preset::H264Profile::High,
                rate_control: VideoRateControl::constant_quality(18),
            },
            audio: AudioCodecConfig::Aac { bitrate_kbps: 192 },
        },
        resolution: crate::preset::Resolution { width: 1_920, height: 1_080 },
        frame_rate: Rational::FPS_25,
        frame_sampling: crate::preset::ExportFrameSampling::FrameHold,
        video_coding: crate::video_encoding::ResolvedVideoCodingStructure::H26xLongGop {
            keyframe_interval_frames: 50,
            max_b_frames: 3,
            closed_gop: true,
            scene_cut: crate::video_encoding::VideoSceneCutPolicy::Disabled,
        },
        sample_aspect_ratio: mondrian_core::SampleAspectRatio::SQUARE,
        field_order: mondrian_core::timeline_data::FieldOrder::Progressive,
        bit_depth,
        video_range,
        chroma_sampling,
        pixel_format,
        color_target: crate::delivery::ResolvedExportColorTarget {
            color_space: ColorSpace::Rec709,
            tone_map: true,
            output_transform: mondrian_core::OutputTransformIntent::mondrian_standard(),
        },
        legalizer: SignalLegalizer::Off,
    }
}

#[test]
fn resident_video_admission_is_exact_and_resource_bounded() {
    let timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p10le",
    );
    delivery.artifact = ResolvedExportArtifactEncoding::MediaFile {
        container: Container::Mkv,
        video: VideoCodecConfig::Hevc {
            profile: HevcProfile::Main10,
            rate_control: VideoRateControl::constant_quality(18),
        },
        audio: AudioCodecConfig::Disabled,
    };
    let plan = qualify_resident_video_export(
        &timeline,
        &delivery,
        ExportAlphaMode::FlattenBlack,
        ExportExecutionResourcePolicy::default(),
    )
    .expect("qualified Main10 resident route");
    assert_eq!(plan.codec, ResidentEncodeCodec::Hevc);
    assert_eq!(plan.bit_depth, ResidentEncodeBitDepth::Ten);
    assert_eq!(plan.colorimetry, ResidentEncodeColorimetry::Rec709);
    assert!(!plan.full_range);
    assert_eq!(plan.surface_pool_size, 8);

    let realtime_priority_policy = ExportExecutionResourcePolicy {
        opportunistic_gpu_acceleration: false,
        ..ExportExecutionResourcePolicy::default()
    };
    assert_eq!(
        qualify_resident_video_export(
            &timeline,
            &delivery,
            ExportAlphaMode::FlattenBlack,
            realtime_priority_policy,
        ),
        Err(ExportResidentEncodeBlocker::ResourceGrant),
        "an opportunistic resident route yields to realtime GPU priority"
    );
}

#[test]
fn resident_h264_admission_rejects_precision_and_constrained_rate_substitution() {
    let timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Eight,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p",
    );
    delivery.artifact = ResolvedExportArtifactEncoding::MediaFile {
        container: Container::Mp4,
        video: VideoCodecConfig::H264 {
            profile: crate::preset::H264Profile::High,
            rate_control: VideoRateControl::constant_quality(23),
        },
        audio: AudioCodecConfig::Disabled,
    };
    let admit = |delivery: &ResolvedExportDeliveryContract| {
        qualify_resident_video_export(
            &timeline,
            delivery,
            ExportAlphaMode::FlattenBlack,
            ExportExecutionResourcePolicy::default(),
        )
    };
    assert_eq!(
        admit(&delivery).expect("exact High8 contract").codec,
        ResidentEncodeCodec::H264High
    );
    delivery.bit_depth = DeliveryBitDepth::Ten;
    assert_eq!(
        admit(&delivery),
        Err(ExportResidentEncodeBlocker::UnsupportedCodec)
    );
    delivery.bit_depth = DeliveryBitDepth::Eight;
    delivery.artifact = ResolvedExportArtifactEncoding::MediaFile {
        container: Container::Mp4,
        video: VideoCodecConfig::H264 {
            profile: crate::preset::H264Profile::High,
            rate_control: VideoRateControl::constrained_quality(23, 8_000, 16_000),
        },
        audio: AudioCodecConfig::Disabled,
    };
    assert_eq!(
        admit(&delivery),
        Err(ExportResidentEncodeBlocker::RateControl)
    );
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "manual Windows qualification; requires DX12, D3D12 Video Process, and D3D12VA HEVC encode"]
fn production_export_queue_runs_same_device_d3d12_resident_hevc() {
    for mode in [
        ResidentExportQualification::Complete,
        ResidentExportQualification::CompleteSilentAudio,
        ResidentExportQualification::CompletePcmAudio,
    ] {
        run_production_export_queue_resident_video_qualification(ResidentEncodeCodec::Hevc, mode);
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "manual NVIDIA qualification; requires Vulkan external memory, CUDA, and NVENC"]
fn production_export_queue_runs_same_device_cuda_resident_hevc() {
    for mode in [
        ResidentExportQualification::Complete,
        ResidentExportQualification::CompleteSilentAudio,
        ResidentExportQualification::CompletePcmAudio,
    ] {
        run_production_export_queue_resident_video_qualification(ResidentEncodeCodec::Hevc, mode);
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "physical macOS qualification; requires unified Metal and observed VideoToolbox hardware encode"]
fn production_export_queue_runs_same_device_metal_resident_hevc() {
    for mode in [
        ResidentExportQualification::Complete,
        ResidentExportQualification::CompleteSilentAudio,
        ResidentExportQualification::CompletePcmAudio,
    ] {
        run_production_export_queue_resident_video_qualification(ResidentEncodeCodec::Hevc, mode);
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "physical macOS H.264 qualification; requires unified Metal and observed VideoToolbox encode"]
fn production_export_queue_runs_same_device_metal_resident_h264() {
    for mode in [
        ResidentExportQualification::Complete,
        ResidentExportQualification::CompleteSilentAudio,
        ResidentExportQualification::CompletePcmAudio,
    ] {
        run_production_export_queue_resident_video_qualification(
            ResidentEncodeCodec::H264High,
            mode,
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "physical macOS H.264 qualification; consuming cancel before a fresh encoder attempt"]
fn production_resident_h264_cancel_consumes_sources_before_retry() {
    run_production_export_queue_resident_video_qualification(
        ResidentEncodeCodec::H264High,
        ResidentExportQualification::CancelRetry,
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "physical H.264 failure/retry qualification after actual native source import"]
fn production_resident_h264_first_frame_failure_consumes_sources_before_retry() {
    run_production_export_queue_resident_video_qualification(
        ResidentEncodeCodec::H264High,
        ResidentExportQualification::RejectFirstFrame,
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "physical H.264 qualification; active grant must reject before native import"]
fn production_resident_h264_native_grant_rejection_precedes_import_and_retry() {
    run_production_export_queue_resident_video_qualification(
        ResidentEncodeCodec::H264High,
        ResidentExportQualification::RejectActiveGrant,
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "physical macOS qualification; cancels actual resident frames before a fresh encoder attempt"]
fn production_resident_export_cancel_consumes_codec_before_retry() {
    run_production_export_queue_resident_video_qualification(
        ResidentEncodeCodec::Hevc,
        ResidentExportQualification::CancelRetry,
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "physical macOS qualification; rejects the first GPU boundary after native decode, then retries"]
fn production_resident_first_frame_failure_consumes_sources_before_retry() {
    run_production_export_queue_resident_video_qualification(
        ResidentEncodeCodec::Hevc,
        ResidentExportQualification::RejectFirstFrame,
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "physical macOS qualification; rejects native visual allocation before GPU import, then retries"]
fn production_resident_native_grant_rejection_precedes_import_and_retry() {
    run_production_export_queue_resident_video_qualification(
        ResidentEncodeCodec::Hevc,
        ResidentExportQualification::RejectActiveGrant,
    );
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResidentExportQualification {
    Complete,
    CompleteSilentAudio,
    CompletePcmAudio,
    CancelRetry,
    RejectFirstFrame,
    RejectActiveGrant,
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
fn run_production_export_queue_resident_video_qualification(
    codec: ResidentEncodeCodec,
    mode: ResidentExportQualification,
) {
    let _gpu_visual = GpuVisualExecutionGuard::activate();
    let frame_count = std::env::var("MONDRIAN_RESIDENT_ENCODE_TEST_FRAMES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (1..=600).contains(value))
        .unwrap_or(3);
    let (bit_depth, signal) = match std::env::var("MONDRIAN_RESIDENT_ENCODE_TEST_SIGNAL").as_deref()
    {
        Ok("rec709-ten") => (DeliveryBitDepth::Ten, ColorSpace::Rec709),
        Ok("pq") => (DeliveryBitDepth::Ten, ColorSpace::Rec2100Pq),
        Ok("hlg") => (DeliveryBitDepth::Ten, ColorSpace::Rec2100Hlg),
        Ok("rec709-eight") | Err(_) => (DeliveryBitDepth::Eight, ColorSpace::Rec709),
        Ok(other) => panic!("unknown resident test signal {other}"),
    };
    let quantizer = std::env::var("MONDRIAN_RESIDENT_ENCODE_TEST_QUANTIZER")
        .map(|value| value.parse::<u8>().expect("integer quantizer"))
        .unwrap_or(18);
    assert!((1..=51).contains(&quantizer));
    let resolution = match std::env::var("MONDRIAN_RESIDENT_ENCODE_TEST_RESOLUTION").as_deref() {
        Ok("1080p") => Resolution { width: 1920, height: 1080 },
        Ok("4k") => Resolution { width: 3840, height: 2160 },
        Err(_) => Resolution { width: 320, height: 180 },
        Ok(other) => panic!("unknown resident test resolution {other}"),
    };
    let video_range = match std::env::var("MONDRIAN_RESIDENT_ENCODE_TEST_RANGE").as_deref() {
        Ok("full") => VideoRange::Full,
        Ok("legal") | Err(_) => VideoRange::Legal,
        Ok(other) => panic!("unknown resident range {other}"),
    };
    let container = match std::env::var("MONDRIAN_RESIDENT_ENCODE_TEST_CONTAINER").as_deref() {
        Ok("mp4") => Container::Mp4,
        Ok("mkv") | Err(_) => Container::Mkv,
        Ok(other) => panic!("unknown resident container {other}"),
    };
    let clip_frames = i64::try_from(frame_count).expect("bounded test frame count");
    let mut sequence = Sequence::new("same-device resident video Export");
    sequence.settings.resolution = resolution;
    sequence.settings.frame_rate = Rational::new(30_000, 1_001);
    sequence.settings.delivery.bit_depth = bit_depth;
    sequence.settings.color.program_output.color_space = signal;
    let time_base = sequence.time_base();
    let mut media = HashMap::new();
    let external_input = std::env::var_os("MONDRIAN_RESIDENT_ENCODE_TEST_INPUT");
    let clip = if let Some(path) = external_input.as_ref() {
        let path = PathBuf::from(path);
        let probe = mondrian_media::probe_media_info(&path).expect("actual source probe");
        let stream = probe.primary_video().expect("actual source video").clone();
        let duration = stream.duration.unwrap_or(probe.duration);
        let source_range = TimelineTimeRange::new(
            TimelineTime::ZERO,
            TimelineTime::new(
                i64::try_from(duration.as_nanos()).expect("bounded source duration"),
                1_000_000_000,
            )
            .unwrap(),
        )
        .unwrap();
        let asset_id = AssetId::new();
        media.insert(
            asset_id,
            crate::preset::ExportMediaDependency {
                source_fingerprint: MediaFileFingerprint::capture(&path),
                path,
                source_container: probe.container,
                source_video_stream: Some(stream.clone()),
                video_stream_index: Some(stream.index),
                picture_source_extent: Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
                    source_range,
                )),
                source_resolution: Some(Resolution { width: stream.width, height: stream.height }),
                picture: Some(stream.picture),
                audio_components: HashMap::new(),
                interpretation: AssetMediaInterpretation::default(),
                color_diagnostic: Some(mondrian_media::VideoColorDiagnostic::from_stream(&stream)),
            },
        );
        Clip::new(asset_id, tt(0, time_base), tt(clip_frames, time_base))
            .expect("actual media clip")
    } else {
        Clip::new_solid_color(
            AssetId::new(),
            mondrian_core::Color::from_rgba8(48, 132, 224, 255),
            tt(0, time_base),
            tt(clip_frames, time_base),
        )
        .expect("bounded solid clip")
    };
    sequence.video_tracks[0].add_clip(clip).expect("selected source placement");
    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        media,
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };
    let mut visual_session = captured_visual_session_for_test(&mut timeline);
    let audio_enabled = matches!(
        mode,
        ResidentExportQualification::CompleteSilentAudio
            | ResidentExportQualification::CompletePcmAudio
    );
    let mut delivery = test_delivery_contract(
        bit_depth,
        video_range,
        ExportChromaSampling::Yuv420,
        if bit_depth == DeliveryBitDepth::Ten {
            "yuv420p10le"
        } else {
            "yuv420p"
        },
    );
    delivery.artifact = ResolvedExportArtifactEncoding::MediaFile {
        container,
        video: if codec == ResidentEncodeCodec::H264High {
            assert_eq!(bit_depth, DeliveryBitDepth::Eight);
            VideoCodecConfig::H264 {
                profile: crate::preset::H264Profile::High,
                rate_control: VideoRateControl::constant_quality(quantizer),
            }
        } else {
            VideoCodecConfig::Hevc {
                profile: if bit_depth == DeliveryBitDepth::Ten {
                    HevcProfile::Main10
                } else {
                    HevcProfile::Main
                },
                rate_control: VideoRateControl::constant_quality(quantizer),
            }
        },
        audio: if audio_enabled {
            AudioCodecConfig::Aac { bitrate_kbps: 192 }
        } else {
            AudioCodecConfig::Disabled
        },
    };
    delivery.resolution =
        crate::preset::Resolution { width: resolution.width, height: resolution.height };
    delivery.color_target.color_space = signal;
    delivery.frame_rate = Rational::new(30_000, 1_001);
    delivery.video_coding = crate::video_encoding::ResolvedVideoCodingStructure::H26xLongGop {
        keyframe_interval_frames: 30,
        max_b_frames: 0,
        closed_gop: true,
        scene_cut: crate::video_encoding::VideoSceneCutPolicy::Disabled,
    };
    let policy = service::ExportExecutionResourcePolicy::default();
    let plan =
        qualify_resident_video_export(&timeline, &delivery, ExportAlphaMode::FlattenBlack, policy)
            .expect("resident route admission");
    let range = compute_timeline_render_range_for_delivery(&timeline, &delivery)
        .expect("bounded render range");
    assert_eq!(range.total_frames, frame_count);
    let directory = tempfile::tempdir().expect("temporary Export directory");
    let audio_input = if audio_enabled {
        let sample_rate = 48_000;
        let channel_layout = AudioChannelLayout::Stereo;
        let (_, sample_frames) =
            timeline_audio_sample_range(range, sample_rate).expect("exact audio sample extent");
        if mode == ResidentExportQualification::CompleteSilentAudio {
            TimelineAudioInput::Silent {
                sample_rate,
                channel_layout,
                analysis: AudioLoudnessReport::digital_silence(sample_frames as u64),
            }
        } else {
            let path = directory.path().join("program-audio.f32le");
            let pcm: Vec<f32> = (0..sample_frames)
                .flat_map(|index| {
                    let sample =
                        (index as f32 * std::f32::consts::TAU * 1_000.0 / sample_rate as f32).sin()
                            * 0.25;
                    [sample, -sample]
                })
                .collect();
            let bytes: Vec<u8> = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
            std::fs::write(&path, bytes).expect("write actual interleaved PCM");
            let mut loudness =
                AudioLoudnessAnalyzer::new(sample_rate, channel_layout).expect("PCM analyzer");
            loudness.observe_interleaved(&pcm).expect("observe actual PCM");
            TimelineAudioInput::PcmFile {
                path,
                sample_rate,
                channel_layout,
                analysis: loudness.finish().expect("actual PCM loudness receipt"),
            }
        }
    } else {
        TimelineAudioInput::Disabled
    };
    let output = directory.path().join(if container == Container::Mp4 {
        "resident-queue.mp4"
    } else {
        "resident-queue.mkv"
    });
    if matches!(
        mode,
        ResidentExportQualification::RejectFirstFrame
            | ResidentExportQualification::RejectActiveGrant
    ) {
        let partial = directory.path().join("first-frame-rejected.mkv");
        let cancellation = ExecutionCancellationToken::new();
        let mut rejected_diagnostics = ExportJobDiagnostics::default();
        let rejected = {
            let _failure = (mode == ResidentExportQualification::RejectFirstFrame)
                .then(GpuBoundaryFailureGuard::activate);
            if mode == ResidentExportQualification::RejectActiveGrant {
                visual_session.gpu_output.visual_active_grant =
                    GpuVisualFrameExecutionResourceGrant::new(1, 1);
            }
            execute_resident_video_export(
                &timeline,
                &delivery,
                range,
                &TimelineAudioInput::Disabled,
                &partial,
                &cancellation,
                &open_execution_gate(),
                &mut |_| {},
                &mut |diagnostics| rejected_diagnostics = diagnostics,
                &mut visual_session,
                ExportRenderInitialDiagnostics {
                    asset_issue_summary: VideoColorDiagnosticIssueAggregate::default(),
                    audio_analysis: None,
                },
                plan,
            )
        };
        assert!(
            matches!(rejected, ResidentExportAttemptOutcome::Failed(_)),
            "{rejected:?}"
        );
        assert_eq!(rejected_diagnostics.visual.resident_encode_frames, 0);
        assert_eq!(rejected_diagnostics.visual.resident_encode_packets, 0);
        assert!(rejected_diagnostics.visual.resident_encode_consuming_shutdown);
        assert!(rejected_diagnostics.visual.native_source_consuming_shutdown);
        assert!(visual_session.decode_context.native_outputs_released());
        assert!(!partial.exists());
        if external_input.is_some() {
            let imported_sources = u64::from(mode == ResidentExportQualification::RejectFirstFrame);
            assert_eq!(
                rejected_diagnostics.visual.gpu_visual_native_sources,
                imported_sources
            );
            assert_eq!(
                rejected_diagnostics.visual.gpu_visual_native_hardware_sources,
                imported_sources
            );
        }
        println!(
            "resident_first_failure_evidence={}",
            serde_json::to_string(&rejected_diagnostics).unwrap()
        );
        visual_session = captured_visual_session_for_test(&mut timeline);
    }
    if mode == ResidentExportQualification::CancelRetry {
        let partial = directory.path().join("canceled-attempt.mkv");
        let cancellation = ExecutionCancellationToken::new();
        let mut canceled_diagnostics = ExportJobDiagnostics::default();
        let canceled = execute_resident_video_export(
            &timeline,
            &delivery,
            range,
            &TimelineAudioInput::Disabled,
            &partial,
            &cancellation,
            &open_execution_gate(),
            &mut |progress| {
                if matches!(
                    progress.detail,
                    service::ExportProgressDetail::Frames { completed: 2, .. }
                ) {
                    cancellation.cancel();
                }
            },
            &mut |diagnostics| canceled_diagnostics = diagnostics,
            &mut visual_session,
            ExportRenderInitialDiagnostics {
                asset_issue_summary: VideoColorDiagnosticIssueAggregate::default(),
                audio_analysis: None,
            },
            plan,
        );
        assert!(
            matches!(canceled, ResidentExportAttemptOutcome::Cancelled),
            "{canceled:?}"
        );
        assert_eq!(canceled_diagnostics.visual.resident_encode_frames, 2);
        assert_eq!(canceled_diagnostics.visual.resident_encode_packets, 2);
        assert!(canceled_diagnostics.visual.resident_encode_consuming_shutdown);
        assert!(canceled_diagnostics.visual.native_source_consuming_shutdown);
        assert!(visual_session.decode_context.native_outputs_released());
        assert!(
            !partial.exists(),
            "canceled video must never reach the final artifact"
        );
        println!(
            "resident_cancel_evidence={}",
            serde_json::to_string(&canceled_diagnostics).unwrap()
        );
        // A fresh move-only codec and cancellation generation render the
        // entire frozen program; no partial output is reused.
        visual_session = captured_visual_session_for_test(&mut timeline);
    }
    let cancellation = ExecutionCancellationToken::new();
    let mut latest = ExportJobDiagnostics::default();
    let outcome = execute_resident_video_export(
        &timeline,
        &delivery,
        range,
        &audio_input,
        &output,
        &cancellation,
        &open_execution_gate(),
        &mut |_| {},
        &mut |diagnostics| latest = diagnostics,
        &mut visual_session,
        ExportRenderInitialDiagnostics {
            asset_issue_summary: VideoColorDiagnosticIssueAggregate::default(),
            audio_analysis: None,
        },
        plan,
    );
    assert!(
        matches!(outcome, ResidentExportAttemptOutcome::Completed),
        "resident queue outcome: {outcome:?}"
    );
    #[cfg(target_os = "macos")]
    assert!(latest.visual.resident_encode_consuming_shutdown);
    println!(
        "resident_source_evidence={}",
        serde_json::to_string(&latest).expect("actual source/transport evidence")
    );
    assert!(latest.visual.native_source_consuming_shutdown);
    if external_input.is_some() {
        assert_eq!(latest.visual.gpu_visual_native_sources, frame_count);
        assert_eq!(
            latest.visual.gpu_visual_native_hardware_sources,
            frame_count
        );
        assert_eq!(latest.visual.gpu_visual_native_software_sources, 0);
        assert_eq!(latest.visual.gpu_visual_native_unobserved_sources, 0);
        assert!(visual_session.decode_context.native_outputs_released());
    }
    assert_eq!(latest.visual.resident_encode_frames, frame_count);
    assert_eq!(latest.color.stage_diagnostics.upload_stages, 0);
    assert_eq!(latest.color.stage_diagnostics.readback_stages, 0);
    assert_eq!(
        latest.visual.resident_encode_video_process_submissions,
        frame_count
    );
    assert_eq!(latest.visual.resident_encode_cpu_pixel_readbacks, 0);
    assert_eq!(latest.visual.resident_encode_rawvideo_pipe_bytes, 0);
    assert_eq!(latest.visual.resident_encode_cpu_pixel_uploads, 0);
    assert_eq!(latest.visual.resident_encode_video_stream_copy_muxes, 1);
    let probe = mondrian_media::probe_media_info(&output).expect("final queue artifact probe");
    assert!(probe.has_video);
    assert_eq!(probe.has_audio, audio_enabled);
    if audio_enabled {
        let audio = probe.primary_audio().expect("muxed AAC stream");
        assert_eq!(audio.sample_rate, 48_000);
        assert_eq!(audio.channels, 2);
        let mut decode_audio = mondrian_media::ffmpeg_command().expect("qualified FFmpeg");
        let decoded_audio = decode_audio
            .args(["-nostdin", "-v", "error", "-xerror", "-i"])
            .arg(&output)
            .args(["-map", "0:a:0", "-c:a", "pcm_f32le", "-f", "f32le", "-"])
            .output()
            .expect("independent full audio decode");
        assert!(decoded_audio.status.success());
        assert!(!decoded_audio.stdout.is_empty());
        assert_eq!(decoded_audio.stdout.len() % 8, 0);
        let peak = decoded_audio
            .stdout
            .chunks_exact(4)
            .map(|sample| f32::from_le_bytes(sample.try_into().unwrap()).abs())
            .fold(0.0_f32, f32::max);
        if mode == ResidentExportQualification::CompleteSilentAudio {
            assert_eq!(peak, 0.0, "silent Program must remain silent after mux");
        } else {
            assert!(peak > 0.1, "PCM Program signal was lost during mux: {peak}");
        }
    }
    let video = probe.primary_video().expect("one output video stream");
    assert_eq!(
        video.picture.field_order,
        Some(mondrian_core::timeline_data::FieldOrder::Progressive)
    );
    assert_eq!(
        (video.width, video.height),
        (resolution.width, resolution.height)
    );
    assert_eq!(video.frame_rate, delivery.frame_rate);
    assert_eq!(
        video.codec,
        if codec == ResidentEncodeCodec::H264High {
            mondrian_core::VideoCodec::H264
        } else {
            mondrian_core::VideoCodec::H265
        }
    );
    assert_eq!(
        video.codec_profile,
        if codec == ResidentEncodeCodec::H264High {
            mondrian_media::VideoCodecProfile::H264High
        } else if bit_depth == DeliveryBitDepth::Ten {
            mondrian_media::VideoCodecProfile::HevcMain10
        } else {
            mondrian_media::VideoCodecProfile::HevcMain
        }
    );
    assert_eq!(
        video.bit_depth,
        if bit_depth == DeliveryBitDepth::Ten {
            10
        } else {
            8
        }
    );
    assert_eq!(
        video.color_range,
        if video_range == VideoRange::Full {
            mondrian_core::DecodedVideoRange::Full
        } else {
            mondrian_core::DecodedVideoRange::Limited
        }
    );
    assert_eq!(
        video.color_interpretation.candidate_color_space,
        Some(signal)
    );
    let mut independent_probe = mondrian_media::ffprobe_command().expect("qualified ffprobe");
    let independent_probe = independent_probe
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_frames",
            "-show_entries",
            "stream=chroma_location,nb_read_frames:frame=key_frame,pict_type,interlaced_frame",
            "-of",
            "json",
        ])
        .arg(&output)
        .output()
        .expect("independent frame/chroma inventory");
    assert!(independent_probe.status.success());
    let inventory: serde_json::Value =
        serde_json::from_slice(&independent_probe.stdout).expect("structured output inventory");
    let streams = inventory["streams"].as_array().expect("coded streams");
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0]["chroma_location"], "left");
    assert_eq!(streams[0]["nb_read_frames"], frame_count.to_string());
    let frames = inventory["frames"].as_array().expect("independently decoded frames");
    assert_eq!(frames.len(), frame_count as usize);
    for (index, frame) in frames.iter().enumerate() {
        assert_eq!(
            frame["interlaced_frame"], 0,
            "coded picture must be progressive"
        );
        assert_eq!(frame["key_frame"], u64::from(index % 30 == 0));
        assert_ne!(
            frame["pict_type"], "B",
            "actual output must obey max_b_frames=0"
        );
    }
    let packets = mondrian_media::capture_video_packet_identity(&output, None)
        .expect("independent final packet identity");
    assert_eq!(packets.packet_count, frame_count);
    let encoder = latest.visual.video_encoder.expect("actual encoder diagnostics");
    assert!(
        encoder.hardware_selected,
        "actual output must prove hardware admission"
    );
    assert_eq!(
        encoder.frame_transport,
        crate::hardware_encoding::ExportVideoEncoderFrameTransport::SameDeviceGpuSurface
    );
    let mut decode = mondrian_media::ffmpeg_command().expect("qualified FFmpeg");
    let decoded = decode
        .args(["-hide_banner", "-v", "error", "-xerror", "-nostdin", "-i"])
        .arg(&output)
        .args(["-map", "0", "-f", "null", "-"])
        .output()
        .expect("independent full artifact decode");
    assert!(
        decoded.status.success(),
        "full decode: {}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    let artifact_bytes = std::fs::read(&output).expect("verified artifact identity");
    println!(
        "resident_artifact_identity={}",
        serde_json::json!({
            "sha256": format!("{:x}", Sha256::digest(&artifact_bytes)),
            "bytes": artifact_bytes.len(),
            "frames": frame_count,
            "independent_full_decode": true,
            "packet_identity_verified": true,
        })
    );
    println!(
        "resident_export_evidence={}",
        serde_json::to_string(&latest).expect("owner-derived diagnostics")
    );
    println!(
        "resident_export_probe={probe:?}; packets={}; artifact_bytes={}",
        packets.packet_count,
        std::fs::metadata(&output).expect("artifact extent").len()
    );
}

#[test]
fn resident_hevc_rejects_alpha_legalizer_and_vbv_before_backend_access() {
    let timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Eight,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p",
    );
    delivery.artifact = ResolvedExportArtifactEncoding::MediaFile {
        container: Container::Mkv,
        video: VideoCodecConfig::Hevc {
            profile: HevcProfile::Main,
            rate_control: VideoRateControl::constant_quality(20),
        },
        audio: AudioCodecConfig::Disabled,
    };
    let policy = ExportExecutionResourcePolicy::default();
    assert_eq!(
        qualify_resident_video_export(&timeline, &delivery, ExportAlphaMode::Preserve, policy,),
        Err(ExportResidentEncodeBlocker::AlphaPreservation)
    );
    delivery.legalizer = SignalLegalizer::ClampRgb;
    assert_eq!(
        qualify_resident_video_export(&timeline, &delivery, ExportAlphaMode::FlattenBlack, policy,),
        Err(ExportResidentEncodeBlocker::Legalizer)
    );
    delivery.legalizer = SignalLegalizer::Off;
    let ResolvedExportArtifactEncoding::MediaFile { video, .. } = &mut delivery.artifact else {
        unreachable!();
    };
    *video = VideoCodecConfig::Hevc {
        profile: HevcProfile::Main,
        rate_control: VideoRateControl::constrained_quality(20, 20_000, 40_000),
    };
    assert_eq!(
        qualify_resident_video_export(&timeline, &delivery, ExportAlphaMode::FlattenBlack, policy,),
        Err(ExportResidentEncodeBlocker::RateControl)
    );
}

#[test]
fn resident_hevc_rejects_unrepresentable_hdr_and_surface_grant() {
    let timeline = timeline_input_with_output_color(ColorSpace::Rec2100Pq);
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Full,
        ExportChromaSampling::Yuv420,
        "yuv420p10le",
    );
    delivery.color_target.color_space = ColorSpace::Rec2100Pq;
    delivery.artifact = ResolvedExportArtifactEncoding::MediaFile {
        container: Container::Mkv,
        video: VideoCodecConfig::Hevc {
            profile: HevcProfile::Main10,
            rate_control: VideoRateControl::constant_quality(18),
        },
        audio: AudioCodecConfig::Disabled,
    };
    assert_eq!(
        qualify_resident_video_export(
            &timeline,
            &delivery,
            ExportAlphaMode::FlattenBlack,
            ExportExecutionResourcePolicy::default(),
        ),
        Err(ExportResidentEncodeBlocker::Signal)
    );
    delivery.video_range = VideoRange::Legal;
    let policy = ExportExecutionResourcePolicy {
        resident_encoder_surface_bytes: 1,
        ..ExportExecutionResourcePolicy::default()
    };
    assert_eq!(
        qualify_resident_video_export(&timeline, &delivery, ExportAlphaMode::FlattenBlack, policy,),
        Err(ExportResidentEncodeBlocker::ResourceGrant)
    );
}

fn timeline_input_with_output_color(output_color_space: ColorSpace) -> TimelineExportSnapshot {
    let mut sequence = Sequence::new("color-validation");
    sequence.settings.color.program_output.color_space = output_color_space;
    let mut prepared_execution = crate::prepare_timeline_export_dependencies(
        &sequence,
        &[],
        TimelineExportRange::SequenceInOut,
        false,
    )
    .expect("prepare test visual snapshot")
    .execution_snapshot()
    .clone();
    prepared_execution
        .visual_mut()
        .install_title_fonts(mondrian_renderer::PreparedBasicTitleFontSet::default())
        .expect("seal empty test title-font closure");
    TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: Some(prepared_execution),
        range: TimelineExportRange::SequenceInOut,
    }
}

fn refresh_test_execution_snapshot(timeline: &mut TimelineExportSnapshot, include_audio: bool) {
    refresh_test_execution_snapshot_with_audio_selection(
        timeline,
        if include_audio {
            crate::preset::ExportAudioProgramSelection::Primary
        } else {
            crate::preset::ExportAudioProgramSelection::Disabled
        },
    );
}

fn refresh_test_execution_snapshot_with_audio_selection(
    timeline: &mut TimelineExportSnapshot,
    audio_selection: crate::preset::ExportAudioProgramSelection,
) {
    let resource_policy = service::ExportExecutionResourcePolicy::default();
    let mut execution = crate::prepare_timeline_export_dependencies_with_audio_selection(
        &timeline.sequence,
        &timeline.sequences,
        timeline.range,
        audio_selection,
    )
    .expect("prepare exact test execution snapshot")
    .execution_snapshot()
    .clone();
    let title_fonts = mondrian_renderer::PreparedBasicTitleFontSet::prepare(
        execution.visual().basic_title_font_queries().iter().cloned(),
        resource_policy.title_font_bytes,
    )
    .expect("freeze exact test Basic Title font closure");
    execution
        .visual_mut()
        .install_title_fonts(title_fonts)
        .expect("seal exact test Basic Title font closure");
    timeline.install_prepared_execution(execution);
}

fn captured_visual_session_for_test(
    timeline: &mut TimelineExportSnapshot,
) -> ExportVisualRenderSession {
    let resource_policy = service::ExportExecutionResourcePolicy::default();
    refresh_test_execution_snapshot(timeline, false);
    ExportVisualRenderSession::for_timeline(0, resource_policy, timeline)
        .expect("admit exact test visual execution snapshot")
}

#[derive(Clone, Copy)]
enum TestCicpTagKind {
    Primaries,
    Transfer,
    Matrix,
}

fn exact_test_cicp_tag(
    kind: TestCicpTagKind,
    ffmpeg_name: &'static str,
) -> mondrian_media::VideoColorTag {
    let (code, canonical_name) = match (kind, ffmpeg_name) {
        (TestCicpTagKind::Primaries, "bt709") => (1, "bt709"),
        (TestCicpTagKind::Primaries, "bt470bg") => (5, "bt470bg"),
        (TestCicpTagKind::Primaries, "smpte170m") => (6, "smpte170m"),
        (TestCicpTagKind::Primaries, "bt2020") => (9, "bt2020"),
        (TestCicpTagKind::Primaries, "smpte432") => (12, "smpte432"),
        (TestCicpTagKind::Transfer, "bt709") => (1, "bt709"),
        (TestCicpTagKind::Transfer, "bt470bg") => (5, "bt470bg"),
        (TestCicpTagKind::Transfer, "smpte170m") => (6, "smpte170m"),
        (TestCicpTagKind::Transfer, "iec61966-2-1") => (13, "iec61966-2-1"),
        (TestCicpTagKind::Transfer, "smpte2084") => (16, "smpte2084"),
        (TestCicpTagKind::Transfer, "arib-std-b67") => (18, "arib-std-b67"),
        (TestCicpTagKind::Matrix, "rgb" | "gbr") => (0, "gbr"),
        (TestCicpTagKind::Matrix, "bt709") => (1, "bt709"),
        (TestCicpTagKind::Matrix, "fcc") => (4, "fcc"),
        (TestCicpTagKind::Matrix, "bt470bg") => (5, "bt470bg"),
        (TestCicpTagKind::Matrix, "smpte170m") => (6, "smpte170m"),
        (TestCicpTagKind::Matrix, "smpte240m") => (7, "smpte240m"),
        (TestCicpTagKind::Matrix, "bt2020nc") => (9, "bt2020nc"),
        _ => panic!("unsupported exact test CICP {ffmpeg_name}"),
    };
    mondrian_media::VideoColorTag {
        code,
        name: Some(canonical_name.to_owned()),
        specified: true,
    }
}

fn test_media_dependency(
    path: PathBuf,
    executable_color_space: Option<ColorSpace>,
    interpretation: AssetMediaInterpretation,
    color_diagnostic: Option<mondrian_media::VideoColorDiagnostic>,
) -> crate::preset::ExportMediaDependency {
    let color_diagnostic = color_diagnostic.or_else(|| {
        executable_color_space.map(|color_space| {
            let tags = color_space
                .ffmpeg_tags()
                .expect("test executable source must have exact standardized tags");
            let metadata = mondrian_media::VideoColorMetadata {
                primaries: exact_test_cicp_tag(TestCicpTagKind::Primaries, tags.color_primaries),
                transfer: exact_test_cicp_tag(TestCicpTagKind::Transfer, tags.color_trc),
                matrix: exact_test_cicp_tag(TestCicpTagKind::Matrix, tags.colorspace),
            };
            let pixel_format = if matches!(tags.colorspace, "rgb" | "gbr") {
                mondrian_media::info::PixelFormat::Rgb24
            } else {
                mondrian_media::info::PixelFormat::Yuv420p
            };
            let sampling =
                mondrian_core::ProvenVideoSampling { pixel_format, bit_depth: 8, has_alpha: false };
            let interpretation =
                mondrian_media::interpret_video_color_metadata(&metadata, Some(sampling), &[]);
            assert_eq!(
                interpretation.executable_color_space_from_probe(
                    Some(sampling),
                    Some(&metadata),
                    &[],
                ),
                Some(color_space),
                "test dependency must carry closed executable CICP evidence"
            );
            mondrian_media::VideoColorDiagnostic {
                color_range: mondrian_media::DecodedVideoRange::Unknown,
                sampling: Some(sampling),
                interpretation,
                metadata: Some(metadata),
                metadata_hints: Vec::new(),
                hdr_metadata: Vec::new(),
            }
        })
    });
    crate::preset::ExportMediaDependency {
        source_fingerprint: MediaFileFingerprint::capture(path.as_path()),
        path,
        source_container: String::new(),
        source_video_stream: None,
        video_stream_index: Some(0),
        picture_source_extent: Some(mondrian_timeline::PictureSourceExtent::Still),
        source_resolution: Some(Resolution { width: 1, height: 1 }),
        picture: Some(Default::default()),
        audio_components: HashMap::new(),
        interpretation,
        color_diagnostic,
    }
}

fn square_picture_geometry(resolution: Resolution) -> ResolvedPictureGeometry {
    ResolvedPictureGeometry::square(resolution).expect("non-empty test picture geometry")
}

fn data_texture_interpretation() -> AssetMediaInterpretation {
    AssetMediaInterpretation {
        payload: AssetColorPayload::NonColorData,
        ..AssetMediaInterpretation::default()
    }
}

#[test]
fn export_temporal_working_sources_reuse_exact_pictures_within_grant() {
    mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("temporal.y4m");
    let mut bytes = b"YUV4MPEG2 W4 H2 F24:1 Ip A1:1 C420jpeg\n".to_vec();
    for luma in [32, 64, 96] {
        bytes.extend_from_slice(b"FRAME\n");
        bytes.extend_from_slice(&[luma; 8]);
        bytes.extend_from_slice(&[128; 4]);
    }
    std::fs::write(&source, bytes).unwrap();
    let mut dependency = test_media_dependency(
        source.clone(),
        None,
        AssetMediaInterpretation::default(),
        None,
    );
    dependency.source_video_stream =
        mondrian_media::probe_media_info(&source).unwrap().primary_video().cloned();
    let mut sequence = Sequence::new("Temporal working sources");
    sequence.settings.color.input.missing_metadata_policy =
        MissingColorMetadataPolicy::AssumeRec709;
    let color = sequence
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .unwrap();
    let asset_id = AssetId::new();
    let route = ExportDecodedSourceRoute::CpuWorking;
    let prep = resolve_export_source_preparation(
        ExportSourcePreparationRequest {
            route,
            asset_id,
            color_space_override: None,
            auto_tone_map: false,
            dependency: &dependency,
            input_video_range: DecodedVideoRangeContract::OverrideLimited,
            color_context: &color,
        },
        None,
    )
    .unwrap();
    let mut decoder = PreviewDecodeSessionContext::new();
    let mut color_session = mondrian_renderer::RenderCpuColorExecutionSession::new(0);
    let cancellation = ExecutionCancellationToken::new();
    let resolution = Resolution { width: 4, height: 2 };
    let mut decode = |frame, retention: &mut ExportTemporalWorkingSources| {
        decode_video_layer_scaled(
            ExportVideoLayerDecodeRequest {
                asset_id,
                dependency: &dependency,
                source_sample: mondrian_core::SourceSampleTarget::covering(
                    TimelineTime::new(frame, 24).unwrap(),
                ),
                decode_resolution: resolution,
                source_resolution: resolution,
                picture_geometry: square_picture_geometry(resolution),
                source_color: prep.source_contract,
                alpha_interpretation: AlphaInterpretation::Straight,
                preparation_intent: prep.preparation_intent.clone(),
            },
            ExportVideoLayerDecodeExecutionContext {
                color_session: &mut color_session,
                decode_context: &mut decoder,
                cancellation: &cancellation,
                route,
                native_import_support: None,
                temporal_working_sources: Some(retention),
            },
        )
        .unwrap()
    };
    let mut retention = ExportTemporalWorkingSources { max_bytes: 0, retained: VecDeque::new() };
    let first = decode(0, &mut retention);
    assert!(retention.retained.is_empty());
    let frame = first.cpu_frame().unwrap().rgba_f32();
    retention.max_bytes = 2 * frame.data.capacity() * std::mem::size_of::<[f32; 4]>();
    let first = decode(0, &mut retention);
    let second = decode(1, &mut retention);
    assert_eq!(retention.retained.len(), 2);
    let first_again = decode(0, &mut retention);
    assert_eq!(first_again.stage_diagnostics.cpu_input_stages, 0);
    assert!(std::ptr::eq(
        first.cpu_frame().unwrap().rgba_f32(),
        first_again.cpu_frame().unwrap().rgba_f32()
    ));
    assert_ne!(
        first.cpu_frame().unwrap().rgba_f32().data,
        second.cpu_frame().unwrap().rgba_f32().data
    );
    decode(2, &mut retention);
    assert_eq!(retention.retained.len(), 2);
    assert_eq!(
        decode(0, &mut retention).stage_diagnostics.cpu_input_stages,
        0
    );
    assert_eq!(
        decode(1, &mut retention).stage_diagnostics.cpu_input_stages,
        1
    );

    // One owner has room for two pictures. Each output prepares its
    // current input before the processor requests the previous one.
    retention.retained.clear();
    let current = decode(1, &mut retention);
    let previous = decode(0, &mut retention);
    retention.touch_current(current.cpu_frame().unwrap());
    // Equal content in a different working allocation has no effect.
    let stale = first.cpu_frame().unwrap();
    let prior = previous.cpu_frame().unwrap();
    assert_eq!(stale.rgba_f32().data, prior.rgba_f32().data);
    assert!(!stale.shares_storage_with(prior));
    retention.touch_current(stale);
    let next = decode(2, &mut retention);
    let history = decode(1, &mut retention);
    assert_eq!(history.stage_diagnostics.cpu_input_stages, 0);
    assert!(history.cpu_frame().unwrap().shares_storage_with(current.cpu_frame().unwrap()));
    retention.touch_current(next.cpu_frame().unwrap());
    decode(0, &mut retention);
    let latest = decode(2, &mut retention);
    assert_eq!(latest.stage_diagnostics.cpu_input_stages, 0);
    assert!(latest.cpu_frame().unwrap().shares_storage_with(next.cpu_frame().unwrap()));
    assert_eq!(retention.retained.len(), 2);
}

#[test]
fn export_assumed_rec709_decodes_untagged_yuv_into_working_color() {
    mondrian_core::ensure_mondrian_default_ocio_loaded().expect("production OCIO");
    let root = tempfile::tempdir().expect("untagged YUV source directory");
    let source = root.path().join("untagged.y4m");
    let mut bytes = b"YUV4MPEG2 W4 H2 F25:1 Ip A1:1 C420jpeg\nFRAME\n".to_vec();
    // Limited-range endpoints have exact 8-bit RGB carriers, independent
    // of swscale's integer rounding at intermediate luma values.
    let codes = [16, 235, 16, 235, 16, 235, 16, 235];
    bytes.extend_from_slice(&codes);
    bytes.extend_from_slice(&[128; 4]);
    std::fs::write(&source, bytes).expect("untagged neutral source");
    let mut dependency = test_media_dependency(
        source.clone(),
        None,
        AssetMediaInterpretation::default(),
        None,
    );
    dependency.source_video_stream = Some(
        mondrian_media::probe_media_info(&source)
            .expect("physical YUV stream")
            .video_streams[0]
            .clone(),
    );
    let mut sequence = Sequence::new("assumed Rec.709 export");
    sequence.settings.color.input.missing_metadata_policy =
        MissingColorMetadataPolicy::AssumeRec709;
    let color_context = sequence
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid context");
    let preparation = resolve_export_source_preparation(
        ExportSourcePreparationRequest {
            route: ExportDecodedSourceRoute::CpuWorking,
            asset_id: AssetId::new(),
            color_space_override: None,
            auto_tone_map: false,
            dependency: &dependency,
            // Range is independently authorized; the test isolates matrix policy.
            input_video_range: DecodedVideoRangeContract::OverrideLimited,
            color_context: &color_context,
        },
        None,
    )
    .expect("missing metadata policy resolves input");
    assert_eq!(
        preparation.resolution_source,
        InputColorResolutionSource::MissingPolicyAssumeRec709
    );
    for (route, alpha) in [
        (
            ExportDecodedSourceRoute::CpuWorking,
            AlphaInterpretation::Straight,
        ),
        (
            ExportDecodedSourceRoute::GpuInput,
            AlphaInterpretation::Straight,
        ),
        (
            ExportDecodedSourceRoute::GpuInput,
            AlphaInterpretation::Premultiplied,
        ),
    ] {
        let mut decoder = PreviewDecodeSessionContext::new();
        let mut color_session = mondrian_renderer::RenderCpuColorExecutionSession::new(0);
        let cancellation = ExecutionCancellationToken::new();
        let decoded = decode_video_layer_scaled(
            ExportVideoLayerDecodeRequest {
                asset_id: AssetId::new(),
                dependency: &dependency,
                source_sample: mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
                decode_resolution: Resolution { width: 4, height: 2 },
                source_resolution: Resolution { width: 4, height: 2 },
                picture_geometry: square_picture_geometry(Resolution { width: 4, height: 2 }),
                source_color: preparation.source_contract,
                alpha_interpretation: alpha,
                preparation_intent: preparation.preparation_intent.clone(),
            },
            ExportVideoLayerDecodeExecutionContext {
                native_import_support: None,
                color_session: &mut color_session,
                decode_context: &mut decoder,
                cancellation: &cancellation,
                route,
                temporal_working_sources: None,
            },
        );
        // Close the real decode session even when reproducing a decode rejection.
        decoder.clear();
        drop(decoder);
        let decoded = decoded.expect("assumed Rec.709 must authorize missing YUV matrix");
        if route == ExportDecodedSourceRoute::GpuInput && alpha == AlphaInterpretation::Straight {
            assert_eq!(
                decoded.decode_diagnostics.as_ref().expect("decode receipt").path,
                mondrian_media::PreviewDecodePath::InProcessFfmpegCpuYuv
            );
            assert_eq!(decoded.stage_diagnostics.cpu_input_stages, 0);
            continue;
        }
        if route == ExportDecodedSourceRoute::GpuInput {
            assert_ne!(
                decoded.decode_diagnostics.as_ref().expect("decode receipt").path,
                mondrian_media::PreviewDecodePath::InProcessFfmpegCpuYuv
            );
            assert!(matches!(
                decoded.pixels,
                DecodedVideoLayerPixels::GpuInput(_)
            ));
            continue;
        }
        let frame = decoded.cpu_frame().expect("CPU working frame").rgba_f32();
        assert_eq!(frame.color_space, color_context.working_color_space());
        assert_eq!(decoded.stage_diagnostics.cpu_input_stages, 1);
        for (pixel, code) in frame.data.iter().zip(codes) {
            let encoded = (f32::from(code) - 16.0) / 219.0;
            let mut reference = [encoded, encoded, encoded, 1.0];
            color_context
                .engine()
                .convert_identity_float(
                    &mut reference,
                    ColorSpace::Rec709.into(),
                    color_context.working_color_space().into(),
                )
                .expect("independent working reference");
            for channel in 0..4 {
                assert!(
                    (pixel[channel] - reference[channel]).abs() <= 1.0e-3,
                    "working pixel {pixel:?}, reference {reference:?}"
                );
            }
        }
    }
    let explicit = resolve_export_source_preparation(
        ExportSourcePreparationRequest {
            route: ExportDecodedSourceRoute::CpuWorking,
            asset_id: AssetId::new(),
            color_space_override: Some(ColorSpace::Rec709),
            auto_tone_map: false,
            dependency: &dependency,
            input_video_range: DecodedVideoRangeContract::OverrideLimited,
            color_context: &color_context,
        },
        None,
    )
    .expect("RGB override resolves color but not missing matrix");
    assert_eq!(
        explicit.resolution_source,
        InputColorResolutionSource::Override
    );
    assert_ne!(explicit.source_contract, preparation.source_contract);
    let mut decoder = PreviewDecodeSessionContext::new();
    let rejected = decoder.decode_cancellable(
        PreviewDecodeRequest::new(
            &dependency.path,
            mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
            PreviewDecodeAccessMode::PlaybackCursor,
            explicit.source_contract,
        ),
        || false,
    );
    decoder.clear();
    drop(decoder);
    assert!(rejected
        .expect_err("RGB override cannot infer matrix")
        .to_string()
        .contains("YUV matrix is unspecified"));
    dependency.interpretation.matrix =
        mondrian_core::timeline_data::MediaMatrixInterpretation::Override {
            matrix: mondrian_core::timeline_data::MediaYuvMatrix::Smpte170M,
        };
    let corrected = resolve_export_source_preparation(
        ExportSourcePreparationRequest {
            route: ExportDecodedSourceRoute::CpuWorking,
            asset_id: AssetId::new(),
            color_space_override: Some(ColorSpace::Rec709),
            auto_tone_map: false,
            dependency: &dependency,
            input_video_range: DecodedVideoRangeContract::OverrideLimited,
            color_context: &color_context,
        },
        None,
    )
    .expect("frozen matrix authority");
    let mut decoder = PreviewDecodeSessionContext::new();
    let decoded = decoder.decode_cancellable(
        PreviewDecodeRequest::new(
            &dependency.path,
            mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
            PreviewDecodeAccessMode::PlaybackCursor,
            corrected.source_contract,
        ),
        || false,
    );
    decoder.clear();
    drop(decoder);
    let mondrian_media::PreviewDecodeOutcome::FloatFrame(frame) =
        decoded.expect("matrix override admits the original source")
    else {
        panic!("unclamped Float32 YUV materialization");
    };
    assert_eq!(
        frame.color_contract.applied_matrix,
        mondrian_media::DecodedVideoMatrix::Smpte170M
    );
}

#[test]
fn export_source_preparation_resolves_rgb_data_texture_without_color_identity() {
    let source = tempfile::NamedTempFile::new().expect("temporary RGB data source");
    std::fs::write(source.path(), b"rgb data identity").expect("write source identity");
    let dependency = test_media_dependency(
        source.path().to_path_buf(),
        Some(ColorSpace::Srgb),
        data_texture_interpretation(),
        None,
    );
    let mut sequence = Sequence::new("data texture export");
    sequence.settings.color.input.missing_metadata_policy = MissingColorMetadataPolicy::RejectMedia;
    let color_context = sequence
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid rejecting context");
    let preparation = resolve_export_source_preparation(
        ExportSourcePreparationRequest {
            route: ExportDecodedSourceRoute::CpuWorking,
            asset_id: AssetId::new(),
            color_space_override: Some(ColorSpace::Rec2100Pq),
            auto_tone_map: true,
            dependency: &dependency,
            input_video_range: DecodedVideoRangeContract::OverrideFull,
            color_context: &color_context,
        },
        None,
    )
    .expect("proven RGB data texture must bypass color management");

    assert_eq!(
        preparation.source_contract,
        PreviewSourceColorContract::data_texture(DecodedVideoRangeContract::OverrideFull)
    );
    assert_eq!(
        preparation.preparation_intent,
        SourceFramePreparationIntent::data_texture(color_context.working_color_space())
    );
    assert_eq!(
        preparation.resolution_source,
        InputColorResolutionSource::DataTexture
    );

    let different_environment = mondrian_core::ProjectColorEnvironment::new(ColorEngine::Aces {
        preset: mondrian_core::AcesConfigPreset::StudioV4Aces2Ocio25,
    });
    let different_engine = sequence
        .settings
        .root_program_color_context(&different_environment)
        .expect("valid ACES context");
    let under_different_engine = resolve_export_source_preparation(
        ExportSourcePreparationRequest {
            route: ExportDecodedSourceRoute::CpuWorking,
            asset_id: AssetId::new(),
            color_space_override: None,
            auto_tone_map: false,
            dependency: &dependency,
            input_video_range: DecodedVideoRangeContract::OverrideFull,
            color_context: &different_engine,
        },
        None,
    )
    .expect("DataTexture identity is independent of OCIO engine and tone mapping");
    assert_eq!(preparation, under_different_engine);
}

#[test]
fn export_source_preparation_rejects_yuv_data_texture_before_decode() {
    let source = tempfile::NamedTempFile::new().expect("temporary YUV data source");
    std::fs::write(source.path(), b"yuv data identity").expect("write source identity");
    let dependency = test_media_dependency(
        source.path().to_path_buf(),
        Some(ColorSpace::Rec709),
        data_texture_interpretation(),
        None,
    );
    let color_context = Sequence::new("rejected YUV data texture")
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid test context");
    let error = resolve_export_source_preparation(
        ExportSourcePreparationRequest {
            route: ExportDecodedSourceRoute::CpuWorking,
            asset_id: AssetId::new(),
            color_space_override: None,
            auto_tone_map: false,
            dependency: &dependency,
            input_video_range: DecodedVideoRangeContract::OverrideLimited,
            color_context: &color_context,
        },
        None,
    )
    .expect_err("YCbCr conversion would alter technical channels and must fail closed");

    assert!(error.contains("data-texture export requires RGB source sampling"));
    assert!(error.contains("Yuv420p"));
}

#[test]
fn unit_media_export_decodes_original_odd_grid_before_small_canvas() {
    use mondrian_effects::*;
    #[derive(Debug)]
    struct UnitFactory;
    impl EffectFloatProcessorFactory for UnitFactory {
        fn image_scale_requirement(&self) -> EffectImageScaleRequirement {
            EffectImageScaleRequirement::Unit
        }
        fn alpha_contract(&self) -> EffectAlphaContract {
            EffectAlphaContract::STRAIGHT_COVERAGE
        }
        fn feedback_budget_bytes(&self) -> usize {
            0
        }
        fn storage(
            &self,
            _: EffectFloatProcessorSizing,
        ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
            panic!("decode/preflight cannot size a provider")
        }
        fn prepare(
            &self,
            _: EffectFloatProcessorPreparation,
            _: &mut EffectProcessorControl<'_>,
        ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
            panic!("decode/preflight cannot prepare a provider")
        }
    }
    let key = format!("test.export.unit-original.{}", AssetId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Unit original source",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Deterministic,
            Arc::new(UnitFactory),
        ),
    )
    .unwrap();
    let effect = instantiate_effect_node(EffectType::External(key)).unwrap();
    let graph = PreparedEffectProgram::prepare(&[effect], &[], test_working_color_space())
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("odd-source.ppm");
    let mut ppm = b"P6\n7 5\n255\n".to_vec();
    ppm.extend_from_slice(&[17, 64, 255].repeat(35));
    std::fs::write(&path, ppm).unwrap();
    let mut dependency = test_media_dependency(
        path.clone(),
        Some(ColorSpace::Srgb),
        data_texture_interpretation(),
        None,
    );
    dependency.source_resolution = Some(Resolution { width: 7, height: 5 });
    dependency.picture = Some(mondrian_core::PictureStreamMetadata {
        sample_aspect_ratio: mondrian_core::SampleAspectRatio::new(4, 3),
        field_order: Some(mondrian_core::timeline_data::FieldOrder::Progressive),
        ..Default::default()
    });
    let asset = AssetId::new();
    let media = TimelineMediaPlan {
        placement: mondrian_core::timeline_data::TimelineClipExecutionRef {
            sequence_id: mondrian_core::SequenceId::new(),
            sequence_revision: mondrian_core::SequenceRevision::INITIAL,
            clip_id: mondrian_core::ClipId::new(),
            clip_time: TimelineTime::ZERO,
            endpoint: mondrian_core::timeline_data::TimelineClipEndpointContext::Ordinary,
        },
        asset_id: asset,
        color_space_override: None,
        pixel_aspect_ratio_override: None,
        field_order_override: None,
        alpha_interpretation: AlphaInterpretation::Straight,
        frame_rate_override: None,
        source_sample: mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
        opacity: 1.0,
        blend_mode: mondrian_core::BlendMode::Normal,
        transform: [1., 0., 0., 0., 1., 0.],
        effect_graph: Arc::clone(&graph),
        frame_seed: 0,
        auto_tone_map: false,
    };
    let sequence = Sequence::new("small export target");
    let context = sequence
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .unwrap();
    let mut session = ExportVisualRenderSession::for_reference_generation(
        701,
        service::ExportExecutionResourcePolicy::default(),
    );
    assert!(session
        .select_heterogeneous_route(
            &graph,
            ExportHeterogeneousPlacement::Media,
            EffectFrameExtent::new(3, 2)
        )
        .unwrap()
        .is_none());
    let mut cache = HashMap::new();
    let canceled = ExecutionCancellationToken::new();
    let dependencies = HashMap::from([(asset, dependency)]);
    let decoded = decode_export_media_plan(
        &dependencies,
        &media,
        Some(Resolution { width: 3, height: 2 }),
        &context,
        &mut cache,
        None,
        None,
        &mut session,
        &canceled,
        ExportDecodedSourceRoute::CpuWorking,
    )
    .unwrap();
    let actual = decoded.cpu_frame().unwrap().rgba_f32();
    assert_eq!((actual.width, actual.height), (7, 5));
    assert_eq!(
        actual.sampling.sample_aspect_ratio(),
        mondrian_core::SampleAspectRatio::new(4, 3).unwrap()
    );
    assert!(actual.sampling.is_unit_scale());
    assert_eq!(
        actual.data,
        vec![[17.0 / 255.0, 64.0 / 255.0, 1.0, 1.0]; 35]
    );
    assert!(cache
        .keys()
        .all(|key| key.decode_resolution == Resolution { width: 7, height: 5 }));
    assert!(decode_export_media_plan(
        &dependencies,
        &media,
        Some(Resolution { width: 3, height: 2 }),
        &context,
        &mut cache,
        None,
        None,
        &mut session,
        &canceled,
        ExportDecodedSourceRoute::GpuInput
    )
    .unwrap_err()
    .contains("complete CPU source route"));
    session.decode_context.clear();
}

#[test]
fn rgb_data_texture_decodes_and_materializes_for_export_without_color_stages() {
    let root = tempfile::tempdir().expect("temporary RGB data directory");
    let source = root.path().join("technical.ppm");
    let mut ppm = b"P6\n1 1\n255\n".to_vec();
    ppm.extend_from_slice(&[17, 64, 255]);
    std::fs::write(&source, ppm).expect("write one-pixel RGB data image");
    let dependency = test_media_dependency(
        source,
        Some(ColorSpace::Srgb),
        data_texture_interpretation(),
        None,
    );
    let color_context = Sequence::new("RGB data texture vertical slice")
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid test context");
    let preparation = resolve_export_source_preparation(
        ExportSourcePreparationRequest {
            route: ExportDecodedSourceRoute::CpuWorking,
            asset_id: AssetId::new(),
            color_space_override: None,
            auto_tone_map: false,
            dependency: &dependency,
            input_video_range: DecodedVideoRangeContract::OverrideFull,
            color_context: &color_context,
        },
        None,
    )
    .expect("resolve RGB data texture");
    let mut decode_context = PreviewDecodeSessionContext::new();
    let mut color_session = mondrian_renderer::RenderCpuColorExecutionSession::new(0);
    let cancellation = ExecutionCancellationToken::new();
    let decoded = decode_video_layer_scaled(
        ExportVideoLayerDecodeRequest {
            asset_id: AssetId::new(),
            dependency: &dependency,
            source_sample: mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
            decode_resolution: Resolution { width: 1, height: 1 },
            source_resolution: Resolution { width: 1, height: 1 },
            picture_geometry: square_picture_geometry(Resolution { width: 1, height: 1 }),
            source_color: preparation.source_contract,
            alpha_interpretation: AlphaInterpretation::Straight,
            preparation_intent: preparation.preparation_intent,
        },
        ExportVideoLayerDecodeExecutionContext {
            native_import_support: None,
            color_session: &mut color_session,
            decode_context: &mut decode_context,
            cancellation: &cancellation,
            route: ExportDecodedSourceRoute::CpuWorking,
            temporal_working_sources: None,
        },
    )
    .expect("decode and prepare RGB data texture");

    assert!(matches!(
        decoded.pixels,
        DecodedVideoLayerPixels::CpuWorking { is_data_texture: true, .. }
    ));
    assert_eq!(
        decoded.stage_diagnostics,
        RenderColorStageDiagnostics::default()
    );
    let pixel = decoded.cpu_frame().expect("CPU data texture").rgba_f32().data[0];
    assert!((pixel[0] - 17.0 / 255.0).abs() < 1.0e-6);
    assert!((pixel[1] - 64.0 / 255.0).abs() < 1.0e-6);
    assert_eq!(pixel[2], 1.0);
    assert_eq!(pixel[3], 1.0);
    assert_eq!(
        decoded.cpu_frame().expect("CPU data texture").rgba_f32().color_space,
        color_context.working_color_space()
    );
}

#[test]
fn export_source_revision_change_is_fail_closed() {
    let root = std::env::temp_dir().join(format!("mondrian-export-revision-{}", JobId::new()));
    std::fs::create_dir_all(&root).expect("create export revision root");
    let source = root.join("source.mov");
    std::fs::write(&source, b"admitted").expect("write admitted source");
    let asset_id = AssetId::new();
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    timeline.media.insert(
        asset_id,
        test_media_dependency(
            source.clone(),
            Some(ColorSpace::Rec709),
            AssetMediaInterpretation::default(),
            None,
        ),
    );
    let replacement = root.join("replacement.mov");
    std::fs::write(&replacement, b"replaced").expect("write same-length replacement");
    std::fs::remove_file(&source).expect("unlink admitted source");
    std::fs::rename(&replacement, &source).expect("install same-length replacement");

    let error = validate_snapshot_media_revisions(&timeline)
        .expect_err("changed source revision must fail closed");
    assert!(error.contains(&asset_id.to_string()));
    assert!(error.contains(source.to_string_lossy().as_ref()));
    assert_eq!(
        std::fs::metadata(&source).expect("replacement metadata").len(),
        b"admitted".len() as u64,
        "the revision gate must not rely on length changes"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn export_source_revision_validation_rejects_incomplete_evidence() {
    let root = std::env::temp_dir().join(format!(
        "mondrian-export-incomplete-revision-{}",
        JobId::new()
    ));
    std::fs::create_dir_all(&root).expect("create export revision root");
    let source = root.join("source.mov");
    std::fs::write(&source, b"admitted source").expect("write admitted source");
    let asset_id = AssetId::new();
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    let mut dependency = test_media_dependency(
        source.clone(),
        Some(ColorSpace::Rec709),
        AssetMediaInterpretation::default(),
        None,
    );
    dependency.source_fingerprint = MediaFileFingerprint::default();
    timeline.media.insert(asset_id, dependency);

    let admitted_error = validate_snapshot_media_revisions(&timeline)
        .expect_err("incomplete admitted revision must fail closed");
    assert!(admitted_error.contains("admitted"));
    assert!(admitted_error.contains("incomplete"));
    assert!(admitted_error.contains(&asset_id.to_string()));

    timeline.media.get_mut(&asset_id).expect("dependency").source_fingerprint =
        MediaFileFingerprint::capture(&source);
    std::fs::remove_file(&source).expect("remove admitted source");
    let actual_error = validate_snapshot_media_revisions(&timeline)
        .expect_err("unobservable current revision must fail closed");
    assert!(actual_error.contains("cannot be observed completely"));
    assert!(actual_error.contains(&asset_id.to_string()));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn export_decode_cache_does_not_cross_root_and_nested_color_contracts() {
    let source = tempfile::NamedTempFile::new().expect("temporary media source");
    std::fs::write(source.path(), b"decode identity").expect("write media source");
    let asset_id = AssetId::new();
    let dependency = test_media_dependency(
        source.path().to_path_buf(),
        Some(ColorSpace::Rec709),
        AssetMediaInterpretation::default(),
        None,
    );
    let root_sequence = Sequence::new("root color context");
    let root_environment = mondrian_core::ProjectColorEnvironment::new(ColorEngine::Aces {
        preset: mondrian_core::AcesConfigPreset::StudioV4Aces2Ocio25,
    });
    let root_context = root_sequence
        .settings
        .root_program_color_context(&root_environment)
        .expect("valid root context");
    let mut nested_working_sequence = Sequence::new("alternate working context");
    nested_working_sequence.settings.color.working_color_space =
        match root_context.working_color_space() {
            WorkingColorSpace::LinearRec709 => WorkingColorSpace::LinearRec2020,
            _ => WorkingColorSpace::LinearRec709,
        };
    let nested_working_context = nested_working_sequence
        .settings
        .root_program_color_context(&root_environment)
        .expect("valid alternate working context");
    let nested_engine_environment = mondrian_core::ProjectColorEnvironment::default();
    let nested_engine_context = root_sequence
        .settings
        .root_program_color_context(&nested_engine_environment)
        .expect("valid alternate engine context");
    let source_resolution = Resolution { width: 3_840, height: 2_160 };
    let decode_resolution = Resolution { width: 1_920, height: 1_080 };
    let build_key = |context: &ProgramColorContext, auto_tone_map: bool| {
        let source_contract = PreviewSourceColorContract::new(
            ColorSpace::Rec709,
            DecodedVideoRangeContract::OverrideFull,
        );
        let preparation_intent = RenderInputTransform::to_working(
            context.working_color_space(),
            auto_tone_map,
            context.engine().clone(),
        )
        .into();
        ExportDecodeCacheKey::new(
            asset_id,
            &dependency,
            mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
            source_contract,
            preparation_intent,
            AlphaInterpretation::Straight,
            decode_resolution,
            source_resolution,
            square_picture_geometry(source_resolution),
        )
        .expect("complete cache identity")
    };
    let root_key = build_key(&root_context, false);
    let nested_working_key = build_key(&nested_working_context, false);
    let nested_engine_key = build_key(&nested_engine_context, false);
    let nested_tone_map_key = build_key(&root_context, true);
    let mut cache = HashMap::new();
    cache.insert(root_key.clone(), "root working pixels");

    assert_eq!(cache.get(&root_key), Some(&"root working pixels"));
    assert_ne!(root_key, nested_working_key);
    assert_ne!(root_key, nested_engine_key);
    assert_ne!(root_key, nested_tone_map_key);
    assert!(!cache.contains_key(&nested_working_key));
    assert!(!cache.contains_key(&nested_engine_key));
    assert!(!cache.contains_key(&nested_tone_map_key));
}

#[test]
fn canceled_export_video_decode_yields_before_opening_the_source() {
    let source = tempfile::NamedTempFile::new().expect("temporary canceled media source");
    std::fs::write(source.path(), b"not opened").expect("write canceled media source");
    let dependency = test_media_dependency(
        source.path().to_path_buf(),
        Some(ColorSpace::Rec709),
        AssetMediaInterpretation::default(),
        None,
    );
    let mut decode_context = PreviewDecodeSessionContext::new();
    let mut color_session = mondrian_renderer::RenderCpuColorExecutionSession::new(0);
    let cancellation = ExecutionCancellationToken::new();
    cancellation.cancel();
    let result = decode_video_layer_scaled(
        ExportVideoLayerDecodeRequest {
            asset_id: AssetId::new(),
            dependency: &dependency,
            source_sample: mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
            decode_resolution: Resolution { width: 16, height: 16 },
            source_resolution: Resolution { width: 16, height: 16 },
            picture_geometry: square_picture_geometry(Resolution { width: 16, height: 16 }),
            source_color: PreviewSourceColorContract::new(
                ColorSpace::Rec709,
                DecodedVideoRangeContract::OverrideLimited,
            ),
            alpha_interpretation: AlphaInterpretation::Straight,
            preparation_intent: RenderInputTransform::to_working(
                WorkingColorSpace::LinearRec709,
                false,
                ColorEngine::mondrian_standard(),
            )
            .into(),
        },
        ExportVideoLayerDecodeExecutionContext {
            native_import_support: None,
            color_session: &mut color_session,
            decode_context: &mut decode_context,
            cancellation: &cancellation,
            route: ExportDecodedSourceRoute::CpuWorking,
            temporal_working_sources: None,
        },
    );
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("canceled export decode must not open the missing source"),
    };

    assert!(error.contains("canceled"));
    assert_eq!(decode_context.resident_session_count(), 0);
}

#[test]
fn export_decode_context_obeys_thread_grant_reuses_and_retires() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let root =
        std::env::temp_dir().join(format!("mondrian-export-decode-context-{}", JobId::new()));
    std::fs::create_dir_all(&root).expect("create export decode context root");
    let source = root.join("two-frames.mp4");
    std::fs::write(&source, FIXTURE).expect("write synthetic H.264 fixture");
    let dependency = test_media_dependency(
        source,
        Some(ColorSpace::Rec709),
        AssetMediaInterpretation::default(),
        None,
    );
    let asset_id = AssetId::new();
    let mut session = ExportVisualRenderSession::for_reference_generation(
        1,
        service::ExportExecutionResourcePolicy {
            visual_decoder_threads_per_session: 1,
            ..service::ExportExecutionResourcePolicy::default()
        },
    );
    let cancellation = ExecutionCancellationToken::new();
    let decode = |source_time: TimelineTime,
                  session: &mut ExportVisualRenderSession|
     -> Arc<DecodedVideoLayer> {
        decode_video_layer_scaled(
            ExportVideoLayerDecodeRequest {
                asset_id,
                dependency: &dependency,
                source_sample: mondrian_core::SourceSampleTarget::covering(source_time),
                decode_resolution: Resolution { width: 16, height: 16 },
                source_resolution: Resolution { width: 16, height: 16 },
                picture_geometry: square_picture_geometry(Resolution { width: 16, height: 16 }),
                source_color: PreviewSourceColorContract::new(
                    ColorSpace::Rec709,
                    DecodedVideoRangeContract::OverrideLimited,
                ),
                alpha_interpretation: AlphaInterpretation::Straight,
                preparation_intent: RenderInputTransform::to_working(
                    WorkingColorSpace::LinearRec709,
                    false,
                    ColorEngine::mondrian_standard(),
                )
                .into(),
            },
            ExportVideoLayerDecodeExecutionContext {
                native_import_support: None,
                color_session: session.composite_scratch.color_execution_mut(),
                decode_context: &mut session.decode_context,
                cancellation: &cancellation,
                route: ExportDecodedSourceRoute::CpuWorking,
                temporal_working_sources: None,
            },
        )
        .unwrap_or_else(|error| {
            panic!("decode export frame at source time {source_time:?}: {error}")
        })
    };

    let first = decode(TimelineTime::ZERO, &mut session);
    let second = decode(tt(1, Rational::new(1, 25)), &mut session);
    assert_eq!(
        first
            .decode_diagnostics
            .as_ref()
            .expect("real decode diagnostics")
            .session_disposition,
        PreviewDecodeSessionDisposition::Opened
    );
    assert_eq!(
        second
            .decode_diagnostics
            .as_ref()
            .expect("real decode diagnostics")
            .session_disposition,
        PreviewDecodeSessionDisposition::Reused
    );
    assert_eq!(second.source_fingerprint, dependency.source_fingerprint);
    assert_eq!(second.video_stream_index, 0);
    assert_eq!(
        second.decode_diagnostics.as_ref().expect("real decode diagnostics").access_mode,
        PreviewDecodeAccessMode::PlaybackCursor
    );
    for frame in [&first, &second] {
        assert_eq!(
            frame
                .decode_diagnostics
                .as_ref()
                .expect("real decode diagnostics")
                .threading_count,
            1,
        );
    }

    let backward = decode(TimelineTime::ZERO, &mut session);
    let backward_diagnostics =
        backward.decode_diagnostics.as_ref().expect("reverse decode diagnostics");
    assert_eq!(
        backward_diagnostics.access_mode,
        PreviewDecodeAccessMode::PlaybackCursor
    );
    if backward_diagnostics.session_disposition != PreviewDecodeSessionDisposition::BypassedCache {
        assert_eq!(backward_diagnostics.threading_count, 1);
    }
    assert_eq!(
        backward_diagnostics.requested_pts,
        backward_diagnostics.selected_pts
    );
    assert_eq!(session.decode_context.resident_session_count(), 1);

    session.release_decode_sessions().expect("consume Export decode sources");
    assert_eq!(session.decode_context.resident_session_count(), 0);
    let reopened = decode(TimelineTime::ZERO, &mut session);
    let diagnostics = reopened.decode_diagnostics.as_ref().expect("reopened decode diagnostics");
    assert_eq!(
        diagnostics.session_disposition,
        PreviewDecodeSessionDisposition::Opened
    );
    assert_eq!(diagnostics.threading_count, 1);
    session
        .release_decode_sessions()
        .expect("consume reopened Export decode source");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn export_decode_rejects_same_length_source_replacement_before_session_open() {
    let root =
        std::env::temp_dir().join(format!("mondrian-export-decode-revision-{}", JobId::new()));
    std::fs::create_dir_all(&root).expect("create export decode revision root");
    let source = root.join("source.mov");
    std::fs::write(&source, b"old-revision").expect("write admitted revision");
    let dependency = test_media_dependency(
        source.clone(),
        Some(ColorSpace::Rec709),
        AssetMediaInterpretation::default(),
        None,
    );
    let replacement = root.join("replacement.mov");
    std::fs::write(&replacement, b"new-revision").expect("write equal-length replacement");
    std::fs::remove_file(&source).expect("unlink admitted revision");
    std::fs::rename(&replacement, &source).expect("install equal-length replacement");
    assert_eq!(
        Some(std::fs::metadata(&source).expect("replacement metadata").len()),
        dependency.source_fingerprint.len
    );

    let mut decode_context = PreviewDecodeSessionContext::new();
    let mut color_session = mondrian_renderer::RenderCpuColorExecutionSession::new(0);
    let cancellation = ExecutionCancellationToken::new();
    let error = decode_video_layer_scaled(
        ExportVideoLayerDecodeRequest {
            asset_id: AssetId::new(),
            dependency: &dependency,
            source_sample: mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
            decode_resolution: Resolution { width: 16, height: 16 },
            source_resolution: Resolution { width: 16, height: 16 },
            picture_geometry: square_picture_geometry(Resolution { width: 16, height: 16 }),
            source_color: PreviewSourceColorContract::new(
                ColorSpace::Rec709,
                DecodedVideoRangeContract::OverrideLimited,
            ),
            alpha_interpretation: AlphaInterpretation::Straight,
            preparation_intent: RenderInputTransform::to_working(
                WorkingColorSpace::LinearRec709,
                false,
                ColorEngine::mondrian_standard(),
            )
            .into(),
        },
        ExportVideoLayerDecodeExecutionContext {
            native_import_support: None,
            color_session: &mut color_session,
            decode_context: &mut decode_context,
            cancellation: &cancellation,
            route: ExportDecodedSourceRoute::CpuWorking,
            temporal_working_sources: None,
        },
    )
    .expect_err("stale export dependency must fail before decoder setup");
    assert!(error.contains("revision"));
    assert_eq!(decode_context.resident_session_count(), 0);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn export_decode_cache_identity_covers_physical_decode_inputs() {
    let source = tempfile::NamedTempFile::new().expect("temporary media source");
    std::fs::write(source.path(), b"decode identity").expect("write media source");
    let asset_id = AssetId::new();
    let dependency = test_media_dependency(
        source.path().to_path_buf(),
        Some(ColorSpace::Rec709),
        AssetMediaInterpretation::default(),
        None,
    );
    let context = Sequence::new("cache identity")
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid test context");
    let source_contract = PreviewSourceColorContract::new(
        ColorSpace::Rec709,
        DecodedVideoRangeContract::OverrideFull,
    );
    let preparation_intent = RenderInputTransform::to_working(
        context.working_color_space(),
        false,
        context.engine().clone(),
    )
    .into();
    let original = ExportDecodeCacheKey::new(
        asset_id,
        &dependency,
        mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
        source_contract,
        preparation_intent,
        AlphaInterpretation::Straight,
        Resolution { width: 1_920, height: 1_080 },
        Resolution { width: 3_840, height: 2_160 },
        square_picture_geometry(Resolution { width: 3_840, height: 2_160 }),
    )
    .expect("complete cache identity");

    let mut changed = original.clone();
    changed.asset_id = AssetId::new();
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.source_path = source.path().with_extension("proxy.mov");
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.source_fingerprint.modified_nanos =
        changed.source_fingerprint.modified_nanos.map(|value| value.wrapping_add(1));
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.video_stream_index = changed.video_stream_index.saturating_add(1);
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.source_sample =
        mondrian_core::SourceSampleTarget::covering(tt(1, Rational::new(1, 25)));
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.source_sample =
        mondrian_core::SourceSampleTarget::strict_predecessor(TimelineTime::ZERO);
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.source_contract =
        PreviewSourceColorContract::new(ColorSpace::Srgb, DecodedVideoRangeContract::OverrideFull);
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.source_contract = PreviewSourceColorContract::new(
        ColorSpace::Rec709,
        DecodedVideoRangeContract::OverrideLimited,
    );
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.preparation_intent =
        SourceFramePreparationIntent::data_texture(WorkingColorSpace::LinearRec709);
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.alpha_interpretation = AlphaInterpretation::Premultiplied;
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.decode_resolution.width /= 2;
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.source_resolution.width /= 2;
    assert_ne!(original, changed);
    let mut changed = original.clone();
    changed.camera_raw = Some(
        mondrian_media::CameraRawDecodeIntent::new(
            mondrian_core::CameraRawAdapter::Dng,
            mondrian_core::CameraRawInterpretation {
                exposure_millistops: 1_000,
                ..mondrian_core::CameraRawInterpretation::default()
            },
        )
        .expect("valid RAW cache identity"),
    );
    assert_ne!(original, changed);
}

#[test]
fn export_picture_dependency_without_physical_stream_fails_closed() {
    let source = tempfile::NamedTempFile::new().expect("temporary media source");
    std::fs::write(source.path(), b"decode identity").expect("write media source");
    let asset_id = AssetId::new();
    let mut dependency = test_media_dependency(
        source.path().to_path_buf(),
        Some(ColorSpace::Rec709),
        AssetMediaInterpretation::default(),
        None,
    );
    dependency.video_stream_index = None;
    let context = Sequence::new("missing physical stream")
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid test context");
    let source_contract = PreviewSourceColorContract::new(
        ColorSpace::Rec709,
        DecodedVideoRangeContract::OverrideLimited,
    );
    let preparation_intent = RenderInputTransform::to_working(
        context.working_color_space(),
        false,
        context.engine().clone(),
    )
    .into();

    let error = ExportDecodeCacheKey::new(
        asset_id,
        &dependency,
        mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
        source_contract,
        preparation_intent,
        AlphaInterpretation::Straight,
        Resolution { width: 1, height: 1 },
        Resolution { width: 1, height: 1 },
        square_picture_geometry(Resolution { width: 1, height: 1 }),
    )
    .expect_err("picture dependency without exact stream must be rejected");
    assert!(error.contains("physical video stream"));
    assert!(error.contains(&asset_id.to_string()));
}

#[test]
fn validated_export_publication_replaces_final_atomically() {
    let root = std::env::temp_dir().join(format!("mondrian-export-publish-{}", JobId::new()));
    std::fs::create_dir_all(&root).expect("create export publication root");
    let final_output = root.join("deliverable.mp4");
    std::fs::write(&final_output, b"prior deliverable").expect("write prior output");
    let mut staging = OwnedPublicationFile::create_sibling(&final_output, "export-test")
        .expect("reserve partial output");
    let partial_output = staging.path().to_path_buf();
    staging
        .file_mut()
        .expect("partial writer")
        .write_all(b"validated deliverable")
        .expect("write partial output");

    let evidence = finalize_export_output(
        staging,
        &final_output,
        ExportOutputPolicy::OverwriteExisting,
    )
    .expect("publish validated output");

    assert_eq!(
        std::fs::read(&final_output).expect("read published output"),
        b"validated deliverable"
    );
    assert_eq!(
        evidence.output_path,
        std::path::absolute(&final_output).expect("absolute")
    );
    assert!(!partial_output.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn publication_reservation_does_not_overwrite_colliding_legacy_partial() {
    let root = std::env::temp_dir().join(format!("mondrian-export-preserve-{}", JobId::new()));
    std::fs::create_dir_all(&root).expect("create export preservation root");
    let final_output = root.join("deliverable.mp4");
    let colliding_partial = root.join("deliverable.mp4.mondrian-collision.partial");
    std::fs::write(&colliding_partial, b"unowned collision").expect("write collision");
    let mut staging = OwnedPublicationFile::create_sibling(&final_output, "export-test")
        .expect("reserve unique partial output");
    assert_ne!(staging.path(), colliding_partial);
    staging
        .file_mut()
        .expect("partial writer")
        .write_all(b"validated deliverable")
        .expect("write partial output");
    finalize_export_output(staging, &final_output, ExportOutputPolicy::CreateNew)
        .expect("publish exact reserved object");

    assert_eq!(
        std::fs::read(&colliding_partial).expect("read preserved collision"),
        b"unowned collision"
    );
    assert_eq!(
        std::fs::read(&final_output).expect("read published output"),
        b"validated deliverable"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn before_namespace_failure_retains_validated_partial_object() {
    let root = std::env::temp_dir().join(format!("mondrian-export-retained-{}", JobId::new()));
    std::fs::create_dir_all(&root).expect("create export preservation root");
    let final_output = root.join("deliverable.mp4");
    std::fs::create_dir(&final_output).expect("create invalid target directory");
    let mut staging = OwnedPublicationFile::create_sibling(&final_output, "export-test")
        .expect("reserve partial output");
    let partial_output = staging.path().to_path_buf();
    staging
        .file_mut()
        .expect("partial writer")
        .write_all(b"validated deliverable")
        .expect("write partial output");

    let failure = finalize_export_output(staging, &final_output, ExportOutputPolicy::CreateNew)
        .expect_err("directory target must fail before namespace publication");
    let ExportPublicationFailure::BeforeNamespace { output_path, retained_partial_path, .. } =
        failure
    else {
        panic!("expected typed pre-namespace publication failure");
    };
    assert_eq!(
        output_path,
        std::path::absolute(&final_output).expect("absolute")
    );
    assert_eq!(
        retained_partial_path.as_deref(),
        Some(partial_output.as_path())
    );
    assert_eq!(
        std::fs::read(&partial_output).expect("read retained validated partial"),
        b"validated deliverable"
    );
    assert!(final_output.is_dir());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn create_only_publication_preserves_file_created_during_export() {
    let root =
        std::env::temp_dir().join(format!("mondrian-export-late-collision-{}", JobId::new()));
    std::fs::create_dir_all(&root).expect("create export collision root");
    let final_output = root.join("deliverable.mp4");
    let mut staging = OwnedPublicationFile::create_sibling(&final_output, "export-test")
        .expect("reserve partial output");
    let partial_output = staging.path().to_path_buf();
    staging
        .file_mut()
        .expect("partial writer")
        .write_all(b"validated deliverable")
        .expect("write partial output");
    std::fs::write(&final_output, b"external deliverable").expect("create competing output");

    let failure = finalize_export_output(staging, &final_output, ExportOutputPolicy::CreateNew)
        .expect_err("create-only publication must not overwrite a late collision");
    let ExportPublicationFailure::BeforeNamespace { retained_partial_path, .. } = failure else {
        panic!("late create-only collision must fail before namespace mutation");
    };
    assert_eq!(
        retained_partial_path.as_deref(),
        Some(partial_output.as_path())
    );
    assert_eq!(
        std::fs::read(&final_output).expect("read competing output"),
        b"external deliverable"
    );
    assert_eq!(
        std::fs::read(&partial_output).expect("read retained validated output"),
        b"validated deliverable"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn replaced_reserved_partial_is_rejected_without_deleting_replacement() {
    let root = std::env::temp_dir().join(format!("mondrian-export-identity-{}", JobId::new()));
    std::fs::create_dir_all(&root).expect("create export identity root");
    let final_output = root.join("deliverable.mp4");
    std::fs::write(&final_output, b"prior deliverable").expect("write prior output");
    let staging = OwnedPublicationFile::create_sibling(&final_output, "export-test")
        .expect("reserve partial output");
    let reservation = staging.release_for_external_writer();
    let partial_output = reservation.path().to_path_buf();
    std::fs::remove_file(&partial_output).expect("remove reserved name");
    std::fs::write(&partial_output, b"foreign replacement").expect("write replacement");

    assert!(
        reservation.reclaim().is_err(),
        "replacement identity must be rejected"
    );
    assert_eq!(
        std::fs::read(&partial_output).expect("read foreign replacement"),
        b"foreign replacement"
    );
    assert_eq!(
        std::fs::read(&final_output).expect("read preserved prior output"),
        b"prior deliverable"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn export_module_has_no_private_windows_publication_implementation() {
    let source = concat!(include_str!("mod.rs"), include_str!("gpu_output.rs"));
    let forbidden = ["Replace", "FileW"].concat();
    assert!(!source.contains(&forbidden));
    let forbidden = ["REPLACEFILE", "_WRITE_THROUGH"].concat();
    assert!(!source.contains(&forbidden));
}

fn test_color_diagnostic(
    source: mondrian_media::VideoColorSpaceSource,
    method: mondrian_media::VideoColorDetectionMethod,
    warning: Option<mondrian_media::VideoColorInterpretationWarning>,
) -> mondrian_media::VideoColorDiagnostic {
    let warnings = warning.into_iter().collect::<Vec<_>>();
    mondrian_media::VideoColorDiagnostic {
        color_range: mondrian_media::DecodedVideoRange::Unknown,
        sampling: None,
        interpretation: mondrian_media::DetectedColorInterpretation {
            candidate_color_space: None,
            confidence: mondrian_media::VideoColorInterpretationConfidence::None,
            source,
            method,
            evidence: Vec::new(),
            warnings: warnings.clone(),
            user_overridable: true,
        },
        metadata: None,
        metadata_hints: Vec::new(),
        hdr_metadata: Vec::new(),
    }
}

fn wait_until(timeout_ms: u64, mut predicate: impl FnMut() -> bool) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed().as_millis() < timeout_ms as u128 {
        if predicate() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn queue_executes_jobs_and_marks_completed() {
    let calls = Arc::new(AtomicUsize::new(0));
    let queue = RenderQueue::new_with_executor(Arc::new(FakeExecutor {
        calls: Arc::clone(&calls),
        delay_ms: 100,
    }));

    let job_id = queue.enqueue(RenderJob::new(dummy_config("out-a.mp4"))).expect("admit export");

    let done = wait_until(2_000, || {
        queue
            .list_jobs()
            .iter()
            .find(|job| job.id == job_id)
            .map(|job| matches!(job.status, JobStatus::Completed))
            .unwrap_or(false)
    });

    assert!(done, "job should complete within timeout");
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[test]
fn export_visual_session_uses_the_frozen_cpu_policy() {
    let caller = std::thread::current().id();
    for workers in [1, 2] {
        let policy = service::ExportExecutionResourcePolicy {
            cpu_visual_execution: mondrian_renderer::TimelineCpuExecutionPolicy::new(workers, 1),
            ..service::ExportExecutionResourcePolicy::default()
        };
        let session = ExportVisualRenderSession::for_reference_generation(1, policy);
        let cpu = session.composite_scratch.cpu_visual_execution_lease();
        let mut results = Vec::new();
        cpu.try_for_each_ordered(
            2,
            [0, 1],
            |index| Ok::<_, ()>((index, std::thread::current().id() != caller)),
            |result| {
                results.push(result);
                Ok(())
            },
        )
        .unwrap();
        let uses_pool = workers > 1;
        assert_eq!(results, [(0, uses_pool), (1, uses_pool)]);
    }
}

#[test]
fn queue_freezes_resource_policy_per_attempt_and_next_attempt_observes_update() {
    let observations = Arc::new(StdMutex::new(Vec::new()));
    let first_started = Arc::new(Barrier::new(2));
    let first_continue = Arc::new(Barrier::new(2));
    let queue = RenderQueue::new_with_executor(Arc::new(ResourcePolicyProbeExecutor {
        calls: AtomicUsize::new(0),
        observations: Arc::clone(&observations),
        first_started: Arc::clone(&first_started),
        first_continue: Arc::clone(&first_continue),
    }));
    let first_policy = service::ExportExecutionResourcePolicy {
        effect_cache_entries: 7,
        visual_decoder_threads_per_session: 1,
        cpu_visual_execution: mondrian_renderer::TimelineCpuExecutionPolicy::new(1, 512),
        ..service::ExportExecutionResourcePolicy::default()
    };
    let second_policy = service::ExportExecutionResourcePolicy {
        effect_cache_entries: 19,
        visual_decoder_threads_per_session: 2,
        cpu_visual_execution: mondrian_renderer::TimelineCpuExecutionPolicy::new(2, 1024),
        ..service::ExportExecutionResourcePolicy::default()
    };
    queue.set_resource_policy(first_policy);
    let first_id = queue
        .enqueue(RenderJob::new(dummy_config("resource-policy-first.mp4")))
        .expect("admit first export");
    first_started.wait();
    queue.set_resource_policy(second_policy);
    first_continue.wait();
    assert!(wait_until(2_000, || {
        queue
            .list_jobs()
            .iter()
            .find(|job| job.id == first_id)
            .is_some_and(|job| job.status.is_terminal())
    }));

    let second_id = queue
        .enqueue(RenderJob::new(dummy_config("resource-policy-second.mp4")))
        .expect("admit second export");
    assert!(wait_until(2_000, || {
        queue
            .list_jobs()
            .iter()
            .find(|job| job.id == second_id)
            .is_some_and(|job| job.status.is_terminal())
    }));

    assert_eq!(
        observations.lock().expect("resource-policy observations").as_slice(),
        &[(first_policy, first_policy), (second_policy, second_policy)]
    );
    assert_eq!(queue.diagnostics().resource_policy, second_policy);
}

#[test]
fn cancelling_pending_job_skips_execution() {
    let calls = Arc::new(AtomicUsize::new(0));
    let queue = RenderQueue::new_with_executor(Arc::new(FakeExecutor {
        calls: Arc::clone(&calls),
        delay_ms: 300,
    }));

    let first_id = queue
        .enqueue(RenderJob::new(dummy_config("out-first.mp4")))
        .expect("admit first export");
    let second_id = queue
        .enqueue(RenderJob::new(dummy_config("out-second.mp4")))
        .expect("admit second export");
    queue.cancel(second_id);

    let done = wait_until(3_000, || {
        let jobs = queue.list_jobs();
        let first_done = jobs
            .iter()
            .find(|job| job.id == first_id)
            .map(|job| matches!(job.status, JobStatus::Completed))
            .unwrap_or(false);
        let second_cancelled = jobs
            .iter()
            .find(|job| job.id == second_id)
            .map(|job| matches!(job.status, JobStatus::Cancelled))
            .unwrap_or(false);
        first_done && second_cancelled
    });

    assert!(done, "first should complete and second should cancel");
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[test]
fn clear_terminal_history_removes_all_terminal_jobs() {
    let calls = Arc::new(AtomicUsize::new(0));
    let queue = RenderQueue::new_with_executor(Arc::new(FakeExecutor {
        calls: Arc::clone(&calls),
        delay_ms: 100,
    }));
    queue
        .enqueue(RenderJob::new(dummy_config("completed.mp4")))
        .expect("admit first terminal");
    queue
        .enqueue(RenderJob::new(dummy_config("second-completed.mp4")))
        .expect("admit second terminal");
    let cancelled = queue
        .enqueue(RenderJob::new(dummy_config("cancelled.mp4")))
        .expect("admit canceled terminal");
    queue.cancel(cancelled);
    assert!(wait_until(2_000, || queue
        .list_jobs()
        .iter()
        .all(|job| job.status.is_terminal())));

    assert!(queue.has_terminal_history());
    assert_eq!(queue.clear_terminal_history(), 3);

    assert!(queue.list_jobs().is_empty());
    assert!(!queue.has_terminal_history());
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[test]
fn cancellation_availability_is_non_allocating_guidance_not_an_outcome() {
    let queue = RenderQueue::new_with_executor(Arc::new(FakeExecutor {
        calls: Arc::new(AtomicUsize::new(0)),
        delay_ms: 0,
    }));
    queue.set_dispatch_enabled(false);
    let job_id = queue
        .enqueue(RenderJob::new(dummy_config("pending-cancel.mp4")))
        .expect("admit pending export");

    assert!(queue.can_cancel(job_id));
    assert!(!queue.can_cancel(JobId::new()));
    assert_eq!(queue.cancel(job_id), ExportCancelOutcome::Requested);
    assert!(!queue.can_cancel(job_id));
    assert!(queue.has_terminal_history());
    assert_eq!(queue.clear_terminal_history(), 1);
}

#[test]
fn queue_exposes_export_job_diagnostics_from_worker() {
    let mut diagnostics = ExportJobDiagnostics::default();
    let mut counts = InputColorResolutionSourceCounts::default();
    counts.record(InputColorResolutionSource::DetectedMetadata);
    counts.record(InputColorResolutionSource::Override);
    diagnostics.color.record_frame_diagnostics(
        counts,
        RenderColorStageDiagnostics {
            total_stages: 2,
            cpu_input_stages: 1,
            cpu_output_stages: 1,
            gpu_blockers: 1,
            gpu_blocker_breakdown: RenderColorStageGpuBlockerBreakdown {
                render_pipeline_not_prepared: 1,
                ..RenderColorStageGpuBlockerBreakdown::default()
            },
            stage_pixels: 8,
            ..RenderColorStageDiagnostics::default()
        },
        TimelineCompositeDiagnostics {
            elements: 3,
            float_linear_composites: 1,
            legacy_rgba8_composites: 1,
            legacy_media_transform: 1,
            ..TimelineCompositeDiagnostics::default()
        },
    );
    let queue = RenderQueue::new_with_executor(Arc::new(DiagnosticExecutor {
        diagnostics: diagnostics.clone(),
    }));

    let job_id = queue
        .enqueue(RenderJob::new(dummy_config("diagnostics.mp4")))
        .expect("admit diagnostic export");

    let done = wait_until(2_000, || {
        queue
            .list_jobs()
            .iter()
            .find(|job| job.id == job_id)
            .map(|job| matches!(job.status, JobStatus::Completed))
            .unwrap_or(false)
    });

    assert!(done, "job should complete within timeout");
    let job = queue
        .list_jobs()
        .into_iter()
        .find(|job| job.id == job_id)
        .expect("diagnostic job");
    assert_eq!(job.diagnostics, diagnostics);
    assert_eq!(job.diagnostics.color.diagnosed_frames, 1);
    assert_eq!(job.diagnostics.color.stage_diagnostics.total_stages, 2);
    assert_eq!(job.diagnostics.color.stage_diagnostics.cpu_input_stages, 1);
    assert_eq!(job.diagnostics.color.stage_diagnostics.cpu_output_stages, 1);
    assert_eq!(job.diagnostics.color.stage_diagnostics.gpu_blockers, 1);
    assert_eq!(
        job.diagnostics
            .color
            .stage_diagnostics
            .gpu_blocker_breakdown
            .render_pipeline_not_prepared,
        1
    );
    assert_eq!(job.diagnostics.color.stage_diagnostics.stage_pixels, 8);
    let composite_summary = job.diagnostics.color.composite_color_path_summary();
    assert_eq!(composite_summary.elements, 3);
    assert_eq!(composite_summary.float_linear_composites, 1);
    assert_eq!(composite_summary.legacy_rgba8_composites, 1);
    assert_eq!(composite_summary.legacy_breakdown.media_transform, 1);
    assert_eq!(
        job.diagnostics.color.summary(),
        Some(ExportJobColorDiagnosticsSummary {
            diagnosed_frames: 1,
            detected_metadata: 1,
            override_count: 1,
            explicit_metadata_or_override: 2,
            gpu_blockers: 1,
            gpu_blocker_breakdown: RenderColorStageGpuBlockerBreakdown {
                render_pipeline_not_prepared: 1,
                ..RenderColorStageGpuBlockerBreakdown::default()
            },
            cpu_input_stages: 1,
            cpu_output_stages: 1,
            float_linear_composites: 1,
            legacy_rgba8_composites: 1,
            legacy_reason_total: 1,
            legacy_breakdown: TimelineCompositeLegacyBreakdown {
                media_transform: 1,
                ..TimelineCompositeLegacyBreakdown::default()
            },
            gpu_path_ready: true,
            ..ExportJobColorDiagnosticsSummary::default()
        })
    );
    assert_eq!(
        job.diagnostics
            .color
            .input_resolution_source_counts
            .explicit_metadata_or_override(),
        2
    );
    let color_report = job
        .diagnostics
        .color_report("export-job-diagnostics")
        .expect("export job color report");
    assert_eq!(
        color_report.schema_version,
        EXPORT_COLOR_HEALTH_REPORT_SCHEMA_VERSION
    );
    assert_eq!(color_report.profile, "export-job-diagnostics");
    assert_eq!(color_report.verdict, ExportColorHealthVerdict::Fail);
    assert_eq!(color_report.summary.diagnosed_frames, 1);
    assert_eq!(color_report.summary.gpu_blockers, 1);
    assert_eq!(color_report.summary.legacy_reason_total, 1);
    assert!(color_report
        .root_causes
        .iter()
        .any(|root| root.code == "export_gpu_color_stage_blocked"));
    assert!(color_report
        .root_causes
        .iter()
        .any(|root| root.code == "legacy_rgba8_composite_path"));
}

#[test]
fn export_color_diagnostics_summary_reports_health_contract() {
    assert_eq!(ExportJobColorDiagnostics::default().summary(), None);

    let mut diagnostics = ExportJobColorDiagnostics::default();
    diagnostics.record_asset_issue_summary(VideoColorDiagnosticIssueAggregate {
        diagnostics: 2,
        diagnostics_with_warnings: 1,
        method_missing_metadata: 1,
        method_decoder_unavailable: 1,
        confidence_none: 1,
        confidence_medium: 1,
        missing_cicp_tags: 1,
        unsupported_cicp_tags: 0,
        decoder_unavailable: 1,
        ..VideoColorDiagnosticIssueAggregate::default()
    });
    let mut counts = InputColorResolutionSourceCounts::default();
    counts.record(InputColorResolutionSource::DetectedMetadata);
    counts.record(InputColorResolutionSource::Override);
    counts.record(InputColorResolutionSource::DataTexture);
    counts.record(InputColorResolutionSource::MissingPolicyAssumeRec709);
    counts.record(InputColorResolutionSource::MissingPolicyRejectMedia);
    diagnostics.record_frame_diagnostics(
        counts,
        RenderColorStageDiagnostics {
            total_stages: 2,
            gpu_color_stages: 2,
            gpu_blockers: 2,
            gpu_blocker_breakdown: RenderColorStageGpuBlockerBreakdown {
                shader_module_not_prepared: 1,
                ocio_resource_bind_group_not_prepared: 1,
                ..RenderColorStageGpuBlockerBreakdown::default()
            },
            stage_pixels: 16,
            ..RenderColorStageDiagnostics::default()
        },
        TimelineCompositeDiagnostics {
            elements: 4,
            float_linear_composites: 2,
            ..TimelineCompositeDiagnostics::default()
        },
    );

    let expected_summary = ExportJobColorDiagnosticsSummary {
        asset_issue_summary: VideoColorDiagnosticIssueAggregate {
            diagnostics: 2,
            diagnostics_with_warnings: 1,
            method_missing_metadata: 1,
            method_decoder_unavailable: 1,
            confidence_none: 1,
            confidence_medium: 1,
            missing_cicp_tags: 1,
            unsupported_cicp_tags: 0,
            decoder_unavailable: 1,
            ..VideoColorDiagnosticIssueAggregate::default()
        },
        diagnosed_frames: 1,
        detected_metadata: 1,
        override_count: 1,
        policy_assumptions: 1,
        data_textures: 1,
        policy_rejections: 1,
        explicit_metadata_or_override: 2,
        gpu_color_stages: 2,
        gpu_blockers: 2,
        gpu_blocker_breakdown: RenderColorStageGpuBlockerBreakdown {
            shader_module_not_prepared: 1,
            ocio_resource_bind_group_not_prepared: 1,
            ..RenderColorStageGpuBlockerBreakdown::default()
        },
        float_linear_composites: 2,
        fully_float_linear: true,
        gpu_path_ready: true,
        ..ExportJobColorDiagnosticsSummary::default()
    };
    assert_eq!(diagnostics.summary(), Some(expected_summary));

    let report = diagnostics
        .health_report("export-health-contract")
        .expect("export health report");
    assert_eq!(
        report.schema_version,
        EXPORT_COLOR_HEALTH_REPORT_SCHEMA_VERSION
    );
    assert_eq!(report.profile, "export-health-contract");
    assert_eq!(report.summary, expected_summary);
    assert_eq!(report.verdict, ExportColorHealthVerdict::Fail);
    assert!(report.checks.iter().any(|check| {
        check.code == "media_warnings" && check.severity == ExportColorHealthSeverity::Warn
    }));
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "input_color_policy_rejected_source"));
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "export_gpu_color_stage_blocked"));
}

#[test]
fn export_transfer_only_failure_has_shared_root_cause_and_action() {
    let mut diagnostics = ExportJobColorDiagnostics::default();
    diagnostics.record_frame_diagnostics(
        InputColorResolutionSourceCounts::default(),
        RenderColorStageDiagnostics {
            upload_stages: 60,
            readback_stages: 87,
            ..RenderColorStageDiagnostics::default()
        },
        TimelineCompositeDiagnostics {
            float_linear_composites: 87,
            ..TimelineCompositeDiagnostics::default()
        },
    );
    let report = diagnostics.health_report("export-transfer-only").expect("health report");
    assert_eq!(report.verdict, ExportColorHealthVerdict::Fail);
    let failures: Vec<_> = report
        .checks
        .iter()
        .filter(|check| check.severity == ExportColorHealthSeverity::Fail)
        .collect();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].code, color_report_vocab::check::TRANSFER_STAGES);
    assert_eq!(failures[0].observed, 147);
    assert_eq!(failures[0].limit, Some(0));
    assert_eq!(report.root_causes.len(), 1);
    let root = &report.root_causes[0];
    assert_eq!(
        color_report_vocab::normalize_root_cause_code(root.code),
        color_report_vocab::root_cause::TRANSFER_STAGE_PRESENT
    );
    assert_eq!(root.severity, ExportColorHealthSeverity::Fail);
    assert_eq!(root.evidence, "transfer_stages=147");
    assert_eq!(report.actions.len(), 1);
    assert_eq!(
        report.actions[0].code,
        color_report_vocab::action::REMOVE_TRANSFER_STAGE
    );

    diagnostics.stage_diagnostics.upload_stages = 0;
    diagnostics.stage_diagnostics.readback_stages = 0;
    let resident = diagnostics.health_report("export-resident").expect("health report");
    assert_eq!(resident.verdict, ExportColorHealthVerdict::Pass);
    assert!(resident.root_causes.is_empty());
    assert!(resident.actions.is_empty());
}

#[test]
fn export_color_health_warns_when_dynamic_hdr_metadata_will_be_stripped() {
    let summary = ExportJobColorDiagnosticsSummary {
        asset_issue_summary: VideoColorDiagnosticIssueAggregate {
            diagnostics: 2,
            diagnostics_with_hdr_metadata: 2,
            hdr_side_data_count: 2,
            diagnostics_with_dynamic_hdr10_plus: 1,
            diagnostics_with_dolby_vision_config: 1,
            ..VideoColorDiagnosticIssueAggregate::default()
        },
        diagnosed_frames: 1,
        fully_float_linear: true,
        gpu_path_ready: true,
        ..ExportJobColorDiagnosticsSummary::default()
    };

    let report = summary.health_report("dynamic-hdr-source");

    assert_eq!(report.verdict, ExportColorHealthVerdict::Warn);
    assert!(report.checks.iter().any(|check| {
        check.code == "dynamic_hdr_metadata_sources"
            && check.severity == ExportColorHealthSeverity::Warn
            && check.observed == 2
    }));
    assert!(report.root_causes.iter().any(|root| {
        root.code == "dynamic_hdr_metadata_not_preserved"
            && root.severity == ExportColorHealthSeverity::Warn
    }));
    assert!(report
        .actions
        .iter()
        .any(|action| action.code == "use_validated_dynamic_hdr_authoring"));
}

#[test]
fn unresolved_effect_domain_is_a_distinct_fail_closed_export_failure() {
    let mut diagnostics = ExportJobColorDiagnostics::default();
    diagnostics.record_frame_diagnostics(
        InputColorResolutionSourceCounts::default(),
        RenderColorStageDiagnostics::default(),
        TimelineCompositeDiagnostics {
            elements: 1,
            blocked_color_domain_composites: 1,
            blocked_adjustment_effect_domain: 1,
            ..TimelineCompositeDiagnostics::default()
        },
    );

    let summary = diagnostics.summary().expect("export color health");
    assert_eq!(summary.legacy_rgba8_composites, 0);
    assert_eq!(summary.blocked_color_domain_composites, 1);
    assert_eq!(summary.domain_blockers.adjustment_effect, 1);

    let report = summary.health_report("effect-domain-blocker");
    assert_eq!(report.verdict, ExportColorHealthVerdict::Fail);
    assert!(report.checks.iter().any(|check| {
        check.code == color_report_vocab::check::EFFECT_DOMAIN_BLOCKERS
            && check.severity == ExportColorHealthSeverity::Fail
            && check.observed == 1
    }));
    assert!(report
        .root_causes
        .iter()
        .any(|root| { root.code == color_report_vocab::root_cause::EFFECT_DOMAIN_UNRESOLVED }));
    assert!(report.actions.iter().any(|action| {
        action.code == color_report_vocab::action::RESOLVE_EFFECT_DOMAIN_TRANSITIONS
    }));
    assert!(!report
        .root_causes
        .iter()
        .any(|root| { root.code == color_report_vocab::root_cause::LEGACY_RGBA8_COMPOSITE_PATH }));
}

/// Exercise the real high-bit CPU render branch with float-path failure
/// injection.
///
/// This test sets `FORCE_FLOAT_BOUNDARY_FAILURE` so that the renderer's
/// `execute_cpu_output_boundary_float` returns `Err` immediately. The
/// export pipeline must refuse to manufacture an `rgba64le` payload from
/// an RGBA8 boundary. We verify:
///
/// 1. Rendering returns an explicit fail-closed error.
/// 2. The GPU failure remains diagnosed independently.
/// 3. No RGBA8 precision fallback is accepted as successful output.
///
/// **Scope note:** the test hook fails `cpu_output_boundary_float` at its
/// wrapper boundary without corrupting the shared `ColorEngine` or OCIO
/// config. This is the sanctioned injection point for long-term
/// fail-closed-path testing.
#[test]
fn high_bit_export_fails_closed_when_float_helper_is_unavailable() {
    let mut seq = Sequence::new("precision-failure-injected");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    let tb = seq.time_base();
    seq.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(200, 100, 50, 255),
                tt(0, tb),
                tt(1, tb),
            )
            .expect("valid clip"),
        )
        .expect("add solid clip");
    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut export_diagnostics = ExportJobColorDiagnostics::default();
    let mut canvas = vec![0u8; 2 * 2 * 8];

    let _gpu_guard = GpuBoundaryFailureGuard::activate();
    let _guard = FloatBoundaryFailureGuard::activate();
    let error = render_timeline_frame_into(
        &timeline,
        0,
        2,
        2,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        None,
        None,
        None,
        Some(&mut export_diagnostics),
    )
    .expect_err("10-bit export must reject RGBA8 precision downgrade");

    assert!(error.contains("high-precision export output boundary failed closed"));
    assert!(error.contains("refusing RGBA8 downgrade"));
    assert_eq!(export_diagnostics.gpu_output_cpu_fallbacks, 1);
    assert_eq!(export_diagnostics.output_precision_failures, 1);
    assert_eq!(
        export_diagnostics.output_precision_failure_reasons.float_boundary_unavailable,
        1
    );

    let report = export_diagnostics
        .health_report("precision-failure-real-path")
        .expect("precision failure health report");
    assert_eq!(
        report.schema_version,
        EXPORT_COLOR_HEALTH_REPORT_SCHEMA_VERSION
    );
    assert_eq!(report.verdict, ExportColorHealthVerdict::Fail);
    assert!(report.checks.iter().any(|check| {
        check.code == "export_output_precision_failures"
            && check.severity == ExportColorHealthSeverity::Fail
    }));
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "export_output_precision_failure"));
    assert!(report
        .actions
        .iter()
        .any(|action| action.code == "inspect_export_float_output_boundary"));
}

#[test]
fn export_color_report_fails_tone_map_without_export_view_transform() {
    let mut diagnostics = ExportJobColorDiagnostics::default();
    diagnostics.record_frame_diagnostics(
        InputColorResolutionSourceCounts::default(),
        RenderColorStageDiagnostics::default(),
        TimelineCompositeDiagnostics {
            elements: 1,
            float_linear_composites: 1,
            ..TimelineCompositeDiagnostics::default()
        },
    );
    diagnostics.record_output_transform_issue(
        ExportOutputTransformIssueReason::ToneMapRequestedWithoutExportViewTransform,
    );

    let summary = diagnostics.summary().expect("summary");
    assert_eq!(summary.output_transform_issues, 1);
    assert_eq!(
        summary
            .output_transform_issue_reasons
            .tone_map_requested_without_export_view_transform,
        1
    );
    assert!(!summary.gpu_path_ready);

    let report = diagnostics.health_report("export-output-transform").expect("health report");
    assert_eq!(report.verdict, ExportColorHealthVerdict::Fail);
    assert!(report.checks.iter().any(|check| {
        check.code == "export_output_transform_issues"
            && check.severity == ExportColorHealthSeverity::Fail
    }));
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "export_output_transform_issue"));
    assert!(report
        .actions
        .iter()
        .any(|action| action.code == "inspect_export_output_intent"));
}

#[test]
fn export_output_boundary_from_context_uses_export_view_when_view_present() {
    let root = SequenceSettings::default()
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid root context");
    let ctx = root
        .for_rendering_view_output(ColorSpace::Srgb)
        .expect("valid sRGB rendering View context");

    let boundary = export_output_boundary_from_context(&ctx).expect("encoded output");
    assert_eq!(boundary.target(), ProgramOutputRole::Export);
    assert!(boundary.ocio_display_view().is_some());
    assert!(boundary.tone_map());
    let dv = boundary.ocio_display_view().expect("resolved display/view");
    assert_eq!(dv.display, "sRGB - Display");
    assert_eq!(dv.view, "Mondrian Standard SDR v2");
}

#[test]
fn export_context_rejects_engine_intent_without_tone_flag() {
    let root = SequenceSettings::default()
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid root context");
    let error = root
        .for_export_output(
            ColorSpace::Rec709,
            false,
            mondrian_core::OutputTransformIntent::mondrian_standard(),
        )
        .expect_err("rendering View without tone-map mode must be rejected");
    assert!(error.to_string().contains("disagrees"), "{error:#}");
}

#[test]
fn export_health_report_no_issue_when_view_present_with_tone_map() {
    let mut diagnostics = ExportJobColorDiagnostics::default();
    diagnostics.record_frame_diagnostics(
        InputColorResolutionSourceCounts::default(),
        RenderColorStageDiagnostics::default(),
        TimelineCompositeDiagnostics {
            elements: 1,
            float_linear_composites: 1,
            ..TimelineCompositeDiagnostics::default()
        },
    );
    // No record_output_transform_issue call — the view was present.

    let summary = diagnostics.summary().expect("summary");
    assert_eq!(summary.output_transform_issues, 0);
    assert_eq!(summary.output_transform_issue_reasons.total(), 0);
    assert_eq!(
        summary
            .output_transform_issue_reasons
            .tone_map_requested_without_export_view_transform,
        0
    );

    let report = diagnostics.health_report("export-with-view").expect("health report");
    assert_eq!(report.verdict, ExportColorHealthVerdict::Pass);
    assert!(!report
        .root_causes
        .iter()
        .any(|root| root.code == "export_output_transform_issue"));
}

/// A versioned engine-owned output intent produces an export-view boundary
/// and records no transform issue; the queue exposes no authoring override.
#[test]
fn export_real_render_with_engine_output_intent_records_no_transform_issue() {
    let mut seq = Sequence::new("engine-output-intent");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Eight;
    let tb = seq.time_base();
    seq.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(128, 128, 128, 255),
                tt(0, tb),
                tt(1, tb),
            )
            .expect("valid clip"),
        )
        .expect("add solid clip");
    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };
    let ctx = timeline
        .sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .expect("valid root context");

    let boundary = export_output_boundary_from_context(&ctx).expect("encoded output");
    // The boundary has a view -> no issue should be recorded.
    assert!(boundary.ocio_display_view().is_some());
    assert!(boundary.tone_map());
    assert_eq!(boundary.target(), ProgramOutputRole::Export);

    let mut diagnostics = ExportJobColorDiagnostics::default();
    let mut canvas = vec![0u8; 2 * 2 * 4];
    let mut visual_session = ExportVisualRenderSession::default();
    let cancellation = ExecutionCancellationToken::new();
    let mut render_context = ExportFrameRenderContext {
        media: &timeline.media,
        color_environment: &timeline.color_environment,
        alpha_mode: ExportAlphaMode::FlattenBlack,
        delivery_pixels: ExportDeliveryPixelContract::unmodified(
            ExportFrameContract::EncodedRgba8Unorm,
        ),
        input_color_counts: None,
        stage_diagnostics: None,
        composite_diagnostics: None,
        export_diagnostics: Some(&mut diagnostics),
        visual_session: &mut visual_session,
        cancellation: &cancellation,
    };
    render_sequence_frame_into(
        &timeline,
        &mut render_context,
        &timeline.sequence,
        0,
        Resolution { width: 2, height: 2 },
        ctx,
        SequenceRenderTarget::Deliverable(&mut canvas),
    )
    .expect("render with engine-owned output intent");

    assert_eq!(canvas.len(), 2 * 2 * 4);
    assert_eq!(diagnostics.output_transform_issues, 0);
    assert_eq!(diagnostics.output_transform_issue_reasons.total(), 0);
}

#[test]
fn export_executes_cross_dissolve_through_shared_working_compositor() {
    let mut sequence = Sequence::new("export Cross Dissolve");
    let time_base = sequence.time_base();
    let left = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::from_rgba8(255, 0, 0, 255),
        tt(0, time_base),
        tt(2, time_base),
    )
    .expect("left solid");
    let right = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::from_rgba8(0, 0, 255, 255),
        tt(2, time_base),
        tt(2, time_base),
    )
    .expect("right solid");
    let (left_id, right_id) = (left.id, right.id);
    sequence.video_tracks[0].add_clip(left).expect("left placement");
    sequence.video_tracks[0].add_clip(right).expect("right placement");
    sequence
        .video_transitions
        .push(mondrian_timeline::VideoTransition::cross_dissolve(
            left_id,
            right_id,
            mondrian_core::TimelineTimeRange::new(tt(1, time_base), tt(2, time_base))
                .expect("transition range"),
        ));
    sequence.validate_author_identities().expect("valid author graph");
    let color_context = sequence
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid test context");
    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };
    let mut output = None;
    let mut composite_diagnostics = TimelineCompositeDiagnostics::default();
    let mut visual_session = captured_visual_session_for_test(&mut timeline);
    let cancellation = ExecutionCancellationToken::new();
    let mut render_context = ExportFrameRenderContext {
        media: &timeline.media,
        color_environment: &timeline.color_environment,
        alpha_mode: ExportAlphaMode::Preserve,
        delivery_pixels: ExportDeliveryPixelContract::unmodified(
            ExportFrameContract::EncodedRgba8Unorm,
        ),
        input_color_counts: None,
        stage_diagnostics: None,
        composite_diagnostics: Some(&mut composite_diagnostics),
        export_diagnostics: None,
        visual_session: &mut visual_session,
        cancellation: &cancellation,
    };

    render_sequence_frame_into(
        &timeline,
        &mut render_context,
        &timeline.sequence,
        2,
        Resolution { width: 1, height: 1 },
        color_context,
        SequenceRenderTarget::Working(&mut output),
    )
    .expect("render Cross Dissolve");

    let frame = output.expect("working output");
    let pixel = frame.rgba_f32().data[0];
    assert!((pixel[0] - 0.5).abs() < 1.0e-6, "unexpected red: {pixel:?}");
    assert_eq!(pixel[1], 0.0);
    assert!(
        (pixel[2] - 0.5).abs() < 1.0e-6,
        "unexpected blue: {pixel:?}"
    );
    assert_eq!(pixel[3], 1.0);
    assert_eq!(composite_diagnostics.float_linear_composites, 1);
    assert_eq!(composite_diagnostics.legacy_rgba8_composites, 0);
}

#[test]
fn export_executes_basic_title_through_shared_working_compositor() {
    let mut sequence = Sequence::new("export Basic Title");
    sequence.settings.resolution = mondrian_core::Resolution { width: 320, height: 180 };
    let time_base = sequence.time_base();
    sequence.video_tracks[0]
        .add_clip(
            Clip::new_basic_title(
                "Mondrian",
                mondrian_core::default_basic_title_font_family(),
                tt(0, time_base),
                tt(24, time_base),
            )
            .expect("Basic Title"),
        )
        .expect("title placement");
    sequence.validate_author_identities().expect("valid author graph");
    let color_context = sequence
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid test context");
    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };
    let mut output = None;
    let mut composite_diagnostics = TimelineCompositeDiagnostics::default();
    let mut visual_session = captured_visual_session_for_test(&mut timeline);
    let cancellation = ExecutionCancellationToken::new();
    let mut render_context = ExportFrameRenderContext {
        media: &timeline.media,
        color_environment: &timeline.color_environment,
        alpha_mode: ExportAlphaMode::Preserve,
        delivery_pixels: ExportDeliveryPixelContract::unmodified(
            ExportFrameContract::EncodedRgba8Unorm,
        ),
        input_color_counts: None,
        stage_diagnostics: None,
        composite_diagnostics: Some(&mut composite_diagnostics),
        export_diagnostics: None,
        visual_session: &mut visual_session,
        cancellation: &cancellation,
    };

    render_sequence_frame_into(
        &timeline,
        &mut render_context,
        &timeline.sequence,
        0,
        Resolution { width: 320, height: 180 },
        color_context,
        SequenceRenderTarget::Working(&mut output),
    )
    .expect("render Basic Title");

    let frame = output.expect("working output");
    assert_eq!(
        frame.descriptor().alpha,
        mondrian_renderer::ColorFrameAlpha::StraightCoverage
    );
    assert!(frame.rgba_f32().data.iter().any(|pixel| pixel[3] > 0.0));
    assert_eq!(composite_diagnostics.float_linear_composites, 1);
    assert_eq!(composite_diagnostics.legacy_rgba8_composites, 0);
}

#[test]
fn nested_basic_title_preserves_child_canvas_and_shared_visual_session() {
    let mut child = Sequence::new("nested Basic Title");
    child.settings.resolution = mondrian_core::Resolution { width: 640, height: 360 };
    let child_time_base = child.time_base();
    child.video_tracks[0]
        .add_clip(
            Clip::new_basic_title(
                "Nested",
                mondrian_core::default_basic_title_font_family(),
                tt(0, child_time_base),
                tt(24, child_time_base),
            )
            .expect("nested Basic Title"),
        )
        .expect("nested title placement");

    let mut root = Sequence::new("root");
    root.settings.resolution = mondrian_core::Resolution { width: 320, height: 180 };
    let root_time_base = root.time_base();
    root.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(
                child.id,
                tt(0, root_time_base),
                tt(24, root_time_base),
                None,
            )
            .expect("nested Sequence clip"),
        )
        .expect("nested Sequence placement");
    root.validate_author_identities().expect("valid root author graph");
    child.validate_author_identities().expect("valid child author graph");
    let color_context = root
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid test context");
    let mut timeline = TimelineExportSnapshot {
        sequence: root,
        sequences: vec![child],
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };
    let mut output = None;
    let mut visual_session = captured_visual_session_for_test(&mut timeline);
    let cancellation = ExecutionCancellationToken::new();
    let mut render_context = ExportFrameRenderContext {
        media: &timeline.media,
        color_environment: &timeline.color_environment,
        alpha_mode: ExportAlphaMode::Preserve,
        delivery_pixels: ExportDeliveryPixelContract::unmodified(
            ExportFrameContract::EncodedRgba8Unorm,
        ),
        input_color_counts: None,
        stage_diagnostics: None,
        composite_diagnostics: None,
        export_diagnostics: None,
        visual_session: &mut visual_session,
        cancellation: &cancellation,
    };

    render_sequence_frame_into(
        &timeline,
        &mut render_context,
        &timeline.sequence,
        0,
        Resolution { width: 320, height: 180 },
        color_context,
        SequenceRenderTarget::Working(&mut output),
    )
    .expect("render nested Basic Title");

    let frame = output.expect("nested working output");
    assert!(frame.rgba_f32().data.iter().any(|pixel| pixel[3] > 0.0));
}

#[test]
#[ignore = "real GPU Export nested residency qualification; run independently"]
fn export_gpu_visual_path_keeps_nested_output_resident_until_final_readback() {
    let _gpu_visual = GpuVisualExecutionGuard::activate();
    let mut child = Sequence::new("GPU nested child");
    child.settings.resolution = Resolution { width: 4, height: 2 };
    let child_time_base = child.time_base();
    child.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(64, 128, 255, 255),
                tt(0, child_time_base),
                tt(1, child_time_base),
            )
            .expect("GPU nested solid"),
        )
        .expect("place GPU nested solid");

    let mut root = Sequence::new("GPU nested root");
    root.settings.resolution = Resolution { width: 4, height: 2 };
    let root_time_base = root.time_base();
    root.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(child.id, tt(0, root_time_base), tt(1, root_time_base), None)
                .expect("GPU nested Sequence"),
        )
        .expect("place GPU nested Sequence");
    let color_environment = mondrian_core::ProjectColorEnvironment::default();
    let color_context = root
        .settings
        .root_program_color_context(&color_environment)
        .expect("GPU nested color context");
    let mut timeline = TimelineExportSnapshot {
        sequence: root,
        sequences: vec![child],
        media: HashMap::new(),
        color_environment,
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };
    let mut visual_session = captured_visual_session_for_test(&mut timeline);
    if visual_session.gpu_output.begin_visual_frame().is_err() {
        eprintln!("skipping Export GPU nested test: no GPU adapter available");
        return;
    }
    let cancellation = ExecutionCancellationToken::new();
    let mut canvas = Vec::new();
    {
        let mut render_context = ExportFrameRenderContext {
            media: &timeline.media,
            color_environment: &timeline.color_environment,
            alpha_mode: ExportAlphaMode::Preserve,
            delivery_pixels: ExportDeliveryPixelContract::unmodified(
                ExportFrameContract::EncodedRgba8Unorm,
            ),
            input_color_counts: None,
            stage_diagnostics: None,
            composite_diagnostics: None,
            export_diagnostics: None,
            visual_session: &mut visual_session,
            cancellation: &cancellation,
        };
        render_sequence_frame_into(
            &timeline,
            &mut render_context,
            &timeline.sequence,
            0,
            Resolution { width: 4, height: 2 },
            color_context,
            SequenceRenderTarget::Deliverable(&mut canvas),
        )
        .expect("Export GPU nested render");
    }

    let diagnostics = visual_session.visual_diagnostics();
    assert_eq!(diagnostics.gpu_visual_nodes_completed, 2);
    assert_eq!(diagnostics.gpu_visual_nested_outputs, 1);
    assert_eq!(diagnostics.gpu_visual_output_readbacks, 1);
    assert!(diagnostics.gpu_visual_peak_active_bytes > 0);
    assert!(diagnostics.gpu_visual_peak_active_textures >= 3);
    assert_eq!(canvas.len(), 4 * 2 * 4);
    assert!(canvas.chunks_exact(4).all(|pixel| pixel[3] == 255));
}

#[test]
#[ignore = "manual real adapter Export GPU backend construction qualification"]
fn active_adapter_constructs_complete_export_gpu_backend() {
    let backend = build_export_gpu_output_runtime(GpuColorFrameWgpuResourcePoolOptions {
        max_per_contract: 0,
        max_retained_bytes: 0,
    })
    .expect("active adapter must construct the production Export GPU backend");
    eprintln!("adapter={:?}", backend.context.adapter.get_info());
}

#[test]
#[ignore = "manual real adapter encoder admission during concurrent playback"]
fn concurrent_playback_policy_keeps_video_encoder_adapter_admission() {
    let policy = service::ExportExecutionResourcePolicy {
        opportunistic_gpu_acceleration: false,
        ..service::ExportExecutionResourcePolicy::default()
    };
    let mut session = ExportVisualRenderSession::for_reference_generation(1, policy);
    let adapter = session
        .active_adapter_identity()
        .expect("video-engine admission must remain independent of Export render-queue use");
    eprintln!("adapter={adapter:?}");
}

#[test]
fn export_rejects_missing_basic_title_font_instead_of_substituting() {
    let mut sequence = Sequence::new("missing Basic Title font");
    sequence.settings.resolution = mondrian_core::Resolution { width: 320, height: 180 };
    let time_base = sequence.time_base();
    sequence.video_tracks[0]
        .add_clip(
            Clip::new_basic_title(
                "Mondrian",
                "Mondrian Font That Must Never Exist 8E43D879",
                tt(0, time_base),
                tt(24, time_base),
            )
            .expect("valid author title"),
        )
        .expect("title placement");
    let color_context = sequence
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid test context");
    let timeline = TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };
    let mut output = None;
    let mut visual_session = ExportVisualRenderSession::default();
    let cancellation = ExecutionCancellationToken::new();
    let mut render_context = ExportFrameRenderContext {
        media: &timeline.media,
        color_environment: &timeline.color_environment,
        alpha_mode: ExportAlphaMode::Preserve,
        delivery_pixels: ExportDeliveryPixelContract::unmodified(
            ExportFrameContract::EncodedRgba8Unorm,
        ),
        input_color_counts: None,
        stage_diagnostics: None,
        composite_diagnostics: None,
        export_diagnostics: None,
        visual_session: &mut visual_session,
        cancellation: &cancellation,
    };

    let error = render_sequence_frame_into(
        &timeline,
        &mut render_context,
        &timeline.sequence,
        0,
        Resolution { width: 320, height: 180 },
        color_context,
        SequenceRenderTarget::Working(&mut output),
    )
    .expect_err("missing font must fail closed");

    assert!(error.contains("Basic Title generation failed closed"));
    assert!(error.contains("Mondrian Font That Must Never Exist 8E43D879"));
    assert!(output.is_none());
}

#[test]
fn direct_export_probe_admits_unresolved_title_font_dependencies() {
    let missing_family = "Mondrian Probe Font That Must Never Exist 73A4146C";
    let mut sequence = Sequence::new("direct probe title-font admission");
    sequence.settings.resolution = mondrian_core::Resolution { width: 320, height: 180 };
    let time_base = sequence.time_base();
    sequence.video_tracks[0]
        .add_clip(
            Clip::new_basic_title(
                "Mondrian",
                missing_family,
                tt(0, time_base),
                tt(24, time_base),
            )
            .expect("valid author title"),
        )
        .expect("title placement");
    let dependencies = crate::prepare_timeline_export_dependencies(
        &sequence,
        &[],
        TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 1 },
        false,
    )
    .expect("prepare unresolved title dependency");
    assert!(dependencies.execution_snapshot().visual().title_fonts().is_none());
    let timeline = TimelineExportSnapshot::captured(
        mondrian_core::ProjectColorEnvironment::default(),
        sequence,
        Vec::new(),
        HashMap::new(),
        TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 1 },
        dependencies.execution_snapshot().clone(),
    );

    let error = export_composite_diagnostics_for_frame(&timeline, 0, 320, 180)
        .expect_err("missing selected font must fail one direct probe admission");

    assert!(
        error.contains(missing_family),
        "unexpected diagnostic: {error}"
    );
    assert!(
        !error.contains("font dependency closure is unavailable"),
        "direct probe skipped font dependency admission: {error}"
    );
}

#[test]
fn export_color_diagnostics_report_fails_closed_without_frame_evidence() {
    let mut diagnostics = ExportJobColorDiagnostics::default();
    diagnostics.record_asset_issue_summary(VideoColorDiagnosticIssueAggregate {
        diagnostics: 1,
        method_missing_metadata: 1,
        confidence_none: 1,
        missing_cicp_tags: 1,
        unsupported_cicp_tags: 0,
        ..VideoColorDiagnosticIssueAggregate::default()
    });

    let report = diagnostics
        .health_report("export-missing-evidence")
        .expect("export health report");
    assert_eq!(report.verdict, ExportColorHealthVerdict::Fail);
    assert_eq!(report.summary.diagnosed_frames, 0);
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "missing_export_color_evidence"));
    assert!(!report
        .root_causes
        .iter()
        .any(|root| { root.code == color_report_vocab::root_cause::LEGACY_RGBA8_COMPOSITE_PATH }));
}

#[test]
fn export_color_diagnostics_summary_surfaces_asset_issues_without_frame_evidence() {
    let mut diagnostics = ExportJobColorDiagnostics::default();
    diagnostics.record_asset_issue_summary(VideoColorDiagnosticIssueAggregate {
        diagnostics: 1,
        method_missing_metadata: 1,
        confidence_none: 1,
        missing_cicp_tags: 1,
        unsupported_cicp_tags: 0,
        ..VideoColorDiagnosticIssueAggregate::default()
    });

    assert_eq!(
        diagnostics.summary(),
        Some(ExportJobColorDiagnosticsSummary {
            asset_issue_summary: VideoColorDiagnosticIssueAggregate {
                diagnostics: 1,
                method_missing_metadata: 1,
                confidence_none: 1,
                missing_cicp_tags: 1,
                unsupported_cicp_tags: 0,
                ..VideoColorDiagnosticIssueAggregate::default()
            },
            gpu_path_ready: true,
            ..ExportJobColorDiagnosticsSummary::default()
        })
    );
}

#[test]
fn export_media_diagnostic_set_scopes_to_referenced_assets_only() {
    let mut sequence = Sequence::new("export-asset-issue-scope");
    let tb = sequence.time_base();
    let direct_id = AssetId::new();
    let nested_id = AssetId::new();
    let unused_id = AssetId::new();
    let nested_sequence_id = mondrian_core::types::SequenceId::new();

    sequence.video_tracks[0]
        .add_clip(Clip::new(direct_id, tt(0, tb), tt(10, tb)).expect("valid clip"))
        .expect("add direct clip");
    let mut nested_track = Track::new_video("nested");
    nested_track
        .add_clip(
            Clip::new_nested_sequence(
                nested_sequence_id,
                tt(0, tb),
                tt(10, tb),
                Some("Nested".to_owned()),
            )
            .expect("valid clip"),
        )
        .expect("add nested clip");
    sequence.video_tracks.push(nested_track);

    let mut nested = Sequence::new("nested-issues");
    nested.id = nested_sequence_id;
    let nested_tb = nested.time_base();
    nested.video_tracks[0]
        .add_clip(Clip::new(nested_id, tt(0, nested_tb), tt(10, nested_tb)).expect("valid clip"))
        .expect("add nested media clip");

    let mut asset_color_diagnostics = HashMap::new();
    asset_color_diagnostics.insert(
        direct_id,
        test_color_diagnostic(
            mondrian_media::VideoColorSpaceSource::MissingMetadata,
            mondrian_media::VideoColorDetectionMethod::MissingMetadata,
            Some(mondrian_media::VideoColorInterpretationWarning::MissingCicpTags),
        ),
    );
    asset_color_diagnostics.insert(
        nested_id,
        test_color_diagnostic(
            mondrian_media::VideoColorSpaceSource::DecoderUnavailable,
            mondrian_media::VideoColorDetectionMethod::DecoderUnavailable,
            Some(mondrian_media::VideoColorInterpretationWarning::DecoderUnavailable),
        ),
    );
    asset_color_diagnostics.insert(
        unused_id,
        test_color_diagnostic(
            mondrian_media::VideoColorSpaceSource::Metadata,
            mondrian_media::VideoColorDetectionMethod::MetadataHint,
            Some(
                mondrian_media::VideoColorInterpretationWarning::PartialCicpTags {
                    detected_color_space: ColorSpace::Rec709,
                },
            ),
        ),
    );

    let media = asset_color_diagnostics
        .into_iter()
        .map(|(asset_id, diagnostic)| {
            (
                asset_id,
                test_media_dependency(
                    PathBuf::from(format!("diagnostic-{asset_id}.mov")),
                    None,
                    AssetMediaInterpretation::default(),
                    Some(diagnostic),
                ),
            )
        })
        .collect();
    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: vec![nested],
        media,
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };
    timeline.prepared_execution = Some(
        crate::prepare_timeline_export_dependencies(
            &timeline.sequence,
            &timeline.sequences,
            timeline.range,
            false,
        )
        .expect("prepare immutable visual diagnostic snapshot")
        .execution_snapshot()
        .clone(),
    );

    assert_eq!(
        export_media_diagnostic_set(&timeline)
            .expect("prepare selected media diagnostics")
            .issue_summary,
        VideoColorDiagnosticIssueAggregate {
            diagnostics: 2,
            diagnostics_with_warnings: 2,
            method_missing_metadata: 1,
            method_decoder_unavailable: 1,
            confidence_none: 2,
            warning_count: 2,
            missing_cicp_tags: 1,
            unsupported_cicp_tags: 0,
            decoder_unavailable: 1,
            ..VideoColorDiagnosticIssueAggregate::default()
        }
    );
}

#[test]
fn export_media_diagnostics_exclude_hidden_muted_and_out_of_range_dependencies() {
    let mut sequence = Sequence::new("selected media diagnostics");
    let rate = sequence.time_base();
    let selected_asset = AssetId::new();
    let range_outside_asset = AssetId::new();
    let hidden_asset = AssetId::new();
    let muted_asset = AssetId::new();
    let nested_selected_asset = AssetId::new();
    let nested_outside_asset = AssetId::new();
    let nested_id = SequenceId::new();

    sequence.video_tracks[0]
        .add_clip(Clip::new(selected_asset, tt(0, rate), tt(10, rate)).expect("selected Clip"))
        .expect("add selected Clip");
    sequence.video_tracks[0]
        .add_clip(
            Clip::new(range_outside_asset, tt(20, rate), tt(10, rate)).expect("range-outside Clip"),
        )
        .expect("add range-outside Clip");
    sequence.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(
                nested_id,
                tt(0, rate),
                tt(10, rate),
                Some("nested".to_owned()),
            )
            .expect("nested Clip"),
        )
        .expect("add nested Clip");

    let mut hidden = Track::new_video("hidden");
    hidden.is_visible = false;
    hidden
        .add_clip(Clip::new(hidden_asset, tt(0, rate), tt(10, rate)).expect("hidden Clip"))
        .expect("add hidden Clip");
    sequence.video_tracks.push(hidden);
    let mut muted = Track::new_video("muted");
    muted.is_muted = true;
    muted
        .add_clip(Clip::new(muted_asset, tt(0, rate), tt(10, rate)).expect("muted Clip"))
        .expect("add muted Clip");
    sequence.video_tracks.push(muted);

    let mut nested = Sequence::new("nested selected diagnostics");
    nested.id = nested_id;
    let nested_rate = nested.time_base();
    nested.video_tracks[0]
        .add_clip(
            Clip::new(
                nested_selected_asset,
                tt(0, nested_rate),
                tt(10, nested_rate),
            )
            .expect("nested selected Clip"),
        )
        .expect("add nested selected Clip");
    nested.video_tracks[0]
        .add_clip(
            Clip::new(
                nested_outside_asset,
                tt(20, nested_rate),
                tt(10, nested_rate),
            )
            .expect("nested outside Clip"),
        )
        .expect("add nested outside Clip");

    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: vec![nested],
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 10 },
    };
    timeline.prepared_execution = Some(
        crate::prepare_timeline_export_dependencies(
            &timeline.sequence,
            &timeline.sequences,
            timeline.range,
            false,
        )
        .expect("prepare immutable selected-range diagnostic snapshot")
        .execution_snapshot()
        .clone(),
    );
    let diagnostics =
        export_media_diagnostic_set(&timeline).expect("selected media diagnostic set");
    let actual = diagnostics.asset_ids.iter().copied().collect::<HashSet<_>>();

    assert_eq!(
        actual,
        HashSet::from([selected_asset, nested_selected_asset])
    );
    assert!(!actual.contains(&range_outside_asset));
    assert!(!actual.contains(&hidden_asset));
    assert!(!actual.contains(&muted_asset));
    assert!(!actual.contains(&nested_outside_asset));
}

#[test]
fn export_color_validation_rejects_camera_log_consumer_codecs() {
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    timeline.sequence.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    let mut config = dummy_config("camera-log.mp4");
    config.preset.color_target =
        crate::preset::ExportColorTarget::Colorimetric(ColorSpace::AppleLogBt2020);

    let err = resolve_timeline_export_delivery(&config, &timeline)
        .expect_err("camera log should reject H.264/MP4 delivery");
    assert!(err.contains("Camera log"));
}

#[test]
fn export_color_validation_allows_camera_log_prores_intermediate() {
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    timeline.sequence.settings.delivery.bit_depth = DeliveryBitDepth::Twelve;

    let mut config = dummy_config("camera-log.mov");
    config.preset = crate::preset::ExportPreset::prores_4444_alpha();
    config.preset.alpha_mode = ExportAlphaMode::FlattenBlack;
    config.preset.color_target =
        crate::preset::ExportColorTarget::Colorimetric(ColorSpace::AppleLogBt2020);

    resolve_timeline_export_delivery(&config, &timeline)
        .expect("camera log ProRes intermediate should pass");
}

#[test]
fn export_alpha_validation_rejects_opaque_delivery_codec() {
    let timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    let mut config = dummy_config("alpha.mp4");
    config.preset.alpha_mode = ExportAlphaMode::Preserve;

    let err = resolve_timeline_export_delivery(&config, &timeline)
        .expect_err("H.264 must not pretend to preserve alpha");

    assert!(err.contains("ProRes 4444"));
}

#[test]
fn export_alpha_validation_allows_mov_prores_4444_xq() {
    let timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    let mut config = dummy_config("alpha.mov");
    config.preset = crate::preset::ExportPreset::prores_4444_alpha();

    resolve_timeline_export_delivery(&config, &timeline)
        .expect("MOV ProRes 4444 XQ should preserve alpha");
}

#[test]
fn export_color_validation_binds_prores_profile_to_real_sample_depth() {
    let timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    let mut config = dummy_config("prores.mov");
    let media = config.preset.media_file_mut().expect("media preset");
    media.container = Container::Mov;
    media.video = VideoCodecConfig::ProRes { profile: ProResProfile::Hq };
    media.video_coding = crate::video_encoding::VideoCodingStructure::IntraOnly;
    config.preset.video_signal = ExportVideoSignal {
        bit_depth: ExportParameter::Explicit(DeliveryBitDepth::Twelve),
        range: ExportParameter::Explicit(VideoRange::Full),
        chroma_sampling: ExportChromaSampling::Yuv422,
    };
    let err = resolve_timeline_export_delivery(&config, &timeline)
        .expect_err("ProRes HQ is a 10-bit profile");
    assert!(err.contains("profile"));

    config.preset.media_file_mut().expect("media preset").video =
        VideoCodecConfig::ProRes { profile: ProResProfile::FourFourFourFourXq };
    config.preset.video_signal = ExportVideoSignal {
        bit_depth: ExportParameter::Explicit(DeliveryBitDepth::Ten),
        range: ExportParameter::Explicit(VideoRange::Full),
        chroma_sampling: ExportChromaSampling::Yuv444,
    };
    let err = resolve_timeline_export_delivery(&config, &timeline)
        .expect_err("ProRes 4444 XQ is a 12-bit profile");
    assert!(err.contains("profile"));
}

#[test]
fn export_color_validation_rejects_static_hdr_write_without_typed_metadata() {
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec2100Pq);
    timeline.sequence.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    timeline.sequence.settings.delivery.static_hdr_metadata_policy =
        StaticHdrMetadataPolicy::WriteAuthored;
    let mut config = dummy_config("hdr-missing-metadata.mp4");
    config.preset = crate::preset::ExportPreset::hevc_main10_aac();

    let err = resolve_timeline_export_delivery(&config, &timeline)
        .expect_err("static HDR writing should require typed metadata");
    assert!(err.contains("SMPTE ST 2086"));
}

#[test]
fn export_color_validation_allows_static_hdr_write_with_typed_metadata() {
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec2100Pq);
    timeline.sequence.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    timeline.sequence.settings.delivery.static_hdr_metadata_policy =
        StaticHdrMetadataPolicy::WriteAuthored;
    timeline.sequence.settings.delivery.hdr_mastering_display =
        Some(VideoMasteringDisplayMetadata::rec2100_1000_nit_reference());
    timeline.sequence.settings.delivery.hdr_content_light =
        Some(VideoContentLightMetadata::rec2100_1000_nit_reference());
    let mut config = dummy_config("hdr-with-metadata.mp4");
    config.preset = crate::preset::ExportPreset::hevc_main10_aac();

    resolve_timeline_export_delivery(&config, &timeline)
        .expect("typed HDR metadata should pass validation");
}

#[test]
fn export_color_validation_binds_content_light_to_standard_view_peak() {
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec2100Pq);
    timeline.sequence.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    timeline.sequence.settings.delivery.static_hdr_metadata_policy =
        StaticHdrMetadataPolicy::WriteAuthored;
    let mut mastering = VideoMasteringDisplayMetadata::rec2100_1000_nit_reference();
    mastering.luminance.as_mut().expect("reference luminance").max =
        mondrian_core::VideoHdrRational::new(4000, 1);
    timeline.sequence.settings.delivery.hdr_mastering_display = Some(mastering);
    timeline.sequence.settings.delivery.hdr_content_light =
        Some(VideoContentLightMetadata::rec2100_1000_nit_reference());
    let mut config = dummy_config("hdr-content-light-contract.mp4");
    config.preset = crate::preset::ExportPreset::hevc_main10_aac();

    resolve_timeline_export_delivery(&config, &timeline)
        .expect("mastering-display capability may exceed the Standard View's content peak");

    timeline.sequence.settings.delivery.hdr_mastering_display =
        Some(VideoMasteringDisplayMetadata::rec2100_1000_nit_reference());
    timeline.sequence.settings.delivery.hdr_content_light = Some(VideoContentLightMetadata {
        max_content_light_level: 1200,
        max_frame_average_light_level: 400,
    });
    let err = resolve_timeline_export_delivery(&config, &timeline)
        .expect_err("MaxCLL must not exceed the fixed Standard View peak");
    assert!(err.contains("峰值为 1000 nit"));
    assert!(err.contains("MaxCLL 声明 1200 nit"));
}

#[test]
fn export_color_validation_rejects_unimplemented_hdr_metadata_backends() {
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec2100Pq);
    timeline.sequence.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    timeline.sequence.settings.delivery.static_hdr_metadata_policy =
        StaticHdrMetadataPolicy::WriteAuthored;
    timeline.sequence.settings.delivery.hdr_mastering_display =
        Some(VideoMasteringDisplayMetadata::rec2100_1000_nit_reference());
    timeline.sequence.settings.delivery.hdr_content_light =
        Some(VideoContentLightMetadata::rec2100_1000_nit_reference());

    for (codec, container, chroma) in [
        (
            VideoCodecConfig::Av1 {
                profile: Av1Profile::Main,
                rate_control: VideoRateControl::constant_quality(24),
            },
            Container::Mp4,
            ExportChromaSampling::Yuv420,
        ),
        (
            VideoCodecConfig::ProRes { profile: ProResProfile::Hq },
            Container::Mov,
            ExportChromaSampling::Yuv422,
        ),
    ] {
        let mut config = dummy_config("hdr-unsupported-metadata.mov");
        let media = config.preset.media_file_mut().expect("media preset");
        media.container = container;
        media.video_coding = match codec {
            VideoCodecConfig::Av1 { .. } => {
                crate::video_encoding::VideoCodingStructure::av1_delivery()
            }
            VideoCodecConfig::ProRes { .. } => {
                crate::video_encoding::VideoCodingStructure::IntraOnly
            }
            _ => unreachable!("test matrix contains only AV1 and ProRes"),
        };
        media.video = codec;
        config.preset.video_signal = ExportVideoSignal {
            bit_depth: ExportParameter::Explicit(DeliveryBitDepth::Ten),
            range: ExportParameter::Explicit(VideoRange::Legal),
            chroma_sampling: chroma,
        };
        config.preset.color_target =
            crate::preset::ExportColorTarget::RenderingView(ColorSpace::Rec2100Pq);

        let err = resolve_timeline_export_delivery(&config, &timeline)
            .expect_err("metadata preservation needs a verified encoder backend");
        assert!(err.contains("HEVC Main10/libx265"));
    }
}

#[test]
fn export_color_validation_requires_explicit_dynamic_hdr_delivery_intent() {
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec2100Pq);
    timeline.sequence.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    timeline.sequence.settings.delivery.static_hdr_metadata_policy =
        StaticHdrMetadataPolicy::WriteAuthored;
    timeline.sequence.settings.delivery.hdr_mastering_display =
        Some(VideoMasteringDisplayMetadata::rec2100_1000_nit_reference());
    timeline.sequence.settings.delivery.hdr_content_light =
        Some(VideoContentLightMetadata::rec2100_1000_nit_reference());
    let asset_id = AssetId::new();
    let tb = timeline.sequence.time_base();
    timeline.sequence.video_tracks[0]
        .add_clip(Clip::new(asset_id, tt(0, tb), tt(10, tb)).expect("valid HDR clip"))
        .expect("add HDR clip");
    let mut diagnostic = test_color_diagnostic(
        mondrian_media::VideoColorSpaceSource::Metadata,
        mondrian_media::VideoColorDetectionMethod::CicpTags,
        None,
    );
    diagnostic.hdr_metadata.push(mondrian_media::VideoHdrMetadataSummary {
        kind: mondrian_media::VideoHdrSideDataKind::DynamicHdr10Plus,
        payload_size: 32,
        payload: None,
    });
    timeline.media.insert(
        asset_id,
        test_media_dependency(
            PathBuf::from("dynamic-hdr.mov"),
            None,
            AssetMediaInterpretation::default(),
            Some(diagnostic),
        ),
    );
    refresh_test_execution_snapshot(&mut timeline, false);
    let mut config = dummy_config("hdr-dynamic-passthrough.mp4");
    config.preset = crate::preset::ExportPreset::hevc_main10_aac();

    resolve_timeline_export_delivery(&config, &timeline)
        .expect("Omit explicitly authorizes rendered output without dynamic metadata");

    timeline
        .sequence
        .dynamic_hdr
        .apply(
            mondrian_timeline::DynamicHdrAuthorEdit::SetDeliveryIntent {
                intent: mondrian_timeline::DynamicHdrDeliveryIntent::PreserveSourceExact {
                    family: mondrian_core::DynamicHdrMetadataFamily::St2094_40Application4,
                },
            },
            timeline.sequence.settings.frame_rate,
        )
        .expect("select exact preservation");
    resolve_timeline_export_delivery(&config, &timeline)
        .expect("detected ST 2094-40 family admits the explicit preservation intent");

    timeline
        .sequence
        .dynamic_hdr
        .apply(
            mondrian_timeline::DynamicHdrAuthorEdit::SetDeliveryIntent {
                intent: mondrian_timeline::DynamicHdrDeliveryIntent::PreserveSourceExact {
                    family: mondrian_core::DynamicHdrMetadataFamily::DolbyVision,
                },
            },
            timeline.sequence.settings.frame_rate,
        )
        .expect("select mismatched preservation family");
    let error = resolve_timeline_export_delivery(&config, &timeline)
        .expect_err("preservation family must be proven by frozen diagnostics");
    assert!(error.contains("Dolby Vision metadata"));
    assert!(error.contains("do not detect that metadata family"));
}

#[test]
fn static_hdr_delivery_ignores_dynamic_metadata_that_cannot_contribute() {
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec2100Pq);
    timeline.sequence.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    timeline.sequence.settings.delivery.static_hdr_metadata_policy =
        StaticHdrMetadataPolicy::WriteAuthored;
    timeline.sequence.settings.delivery.hdr_mastering_display =
        Some(VideoMasteringDisplayMetadata::rec2100_1000_nit_reference());
    timeline.sequence.settings.delivery.hdr_content_light =
        Some(VideoContentLightMetadata::rec2100_1000_nit_reference());
    let rate = timeline.sequence.time_base();
    timeline.sequence.video_tracks[0]
        .add_clip(
            Clip::new(AssetId::new(), tt(0, rate), tt(10, rate)).expect("selected ordinary Clip"),
        )
        .expect("add selected ordinary Clip");

    let outside_id = AssetId::new();
    timeline.sequence.video_tracks[0]
        .add_clip(
            Clip::new(outside_id, tt(20, rate), tt(10, rate)).expect("range-outside HDR Clip"),
        )
        .expect("add range-outside HDR Clip");
    let hidden_id = AssetId::new();
    let mut hidden = Track::new_video("hidden HDR");
    hidden.is_visible = false;
    hidden
        .add_clip(Clip::new(hidden_id, tt(0, rate), tt(10, rate)).expect("hidden HDR Clip"))
        .expect("add hidden HDR Clip");
    timeline.sequence.video_tracks.push(hidden);
    let muted_id = AssetId::new();
    let mut muted = Track::new_video("muted HDR");
    muted.is_muted = true;
    muted
        .add_clip(Clip::new(muted_id, tt(0, rate), tt(10, rate)).expect("muted HDR Clip"))
        .expect("add muted HDR Clip");
    timeline.sequence.video_tracks.push(muted);

    for asset_id in [outside_id, hidden_id, muted_id] {
        let mut diagnostic = test_color_diagnostic(
            mondrian_media::VideoColorSpaceSource::Metadata,
            mondrian_media::VideoColorDetectionMethod::CicpTags,
            None,
        );
        diagnostic.hdr_metadata.push(mondrian_media::VideoHdrMetadataSummary {
            kind: mondrian_media::VideoHdrSideDataKind::DynamicHdr10Plus,
            payload_size: 32,
            payload: None,
        });
        timeline.media.insert(
            asset_id,
            test_media_dependency(
                PathBuf::from(format!("{asset_id}-dynamic-hdr.mov")),
                None,
                AssetMediaInterpretation::default(),
                Some(diagnostic),
            ),
        );
    }
    timeline.range = TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 10 };
    refresh_test_execution_snapshot(&mut timeline, false);
    let mut config = dummy_config("hdr-selected-range.mp4");
    config.preset = crate::preset::ExportPreset::hevc_main10_aac();

    resolve_timeline_export_delivery(&config, &timeline)
        .expect("non-contributing dynamic HDR metadata must not block static HDR delivery");
}

#[test]
fn export_color_validation_requires_explicit_srgb_for_untagged_gif() {
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    timeline.sequence.settings.delivery.bit_depth = DeliveryBitDepth::Eight;
    let mut config = dummy_config("untagged.gif");
    let media = config.preset.media_file_mut().expect("media preset");
    media.container = Container::Gif;
    media.video = VideoCodecConfig::Gif { colors: 256, dither: true };
    media.video_coding = crate::video_encoding::VideoCodingStructure::IntraOnly;
    media.audio = AudioCodecConfig::Disabled;
    config.preset.video_signal = ExportVideoSignal {
        bit_depth: ExportParameter::Explicit(DeliveryBitDepth::Eight),
        range: ExportParameter::Explicit(VideoRange::Full),
        chroma_sampling: ExportChromaSampling::Rgb,
    };

    let err = resolve_timeline_export_delivery(&config, &timeline)
        .expect_err("untagged GIF must not imply sRGB");

    assert!(err.contains("显式 sRGB"));
}

#[test]
fn timeline_render_range_respects_marked_in_out() {
    let mut seq = Sequence::new("range-test");
    let tb = seq.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(200, tb)).expect("valid clip");
    seq.video_tracks[0].add_clip(clip).expect("add clip");
    seq.in_point = Some(tt(40, tb));
    seq.out_point = Some(tt(99, tb));

    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let range = compute_timeline_render_range(&timeline).expect("valid render range");
    assert_eq!(range.evaluation_frame(0), Ok(40));
    assert_eq!(range.total_frames, 60);
}

#[test]
fn timeline_render_range_can_export_entire_sequence() {
    let mut seq = Sequence::new("range-entire-test");
    let tb = seq.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(200, tb)).expect("valid clip");
    seq.video_tracks[0].add_clip(clip).expect("add clip");
    seq.in_point = Some(tt(40, tb));
    seq.out_point = Some(tt(99, tb));

    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::EntireSequence,
    };

    let range = compute_timeline_render_range(&timeline).expect("valid render range");
    assert_eq!(range.evaluation_frame(0), Ok(0));
    assert_eq!(range.total_frames, 200);
}

#[test]
fn timeline_render_range_converts_cadence_without_duration_drift() {
    let mut seq = Sequence::new("cadence-conversion");
    seq.settings.frame_rate = Rational::FPS_24;
    let tb = seq.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(24, tb)).expect("one second clip");
    seq.video_tracks[0].add_clip(clip).expect("add clip");
    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::EntireSequence,
    };
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Eight,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p",
    );
    delivery.frame_rate = Rational::FPS_30;

    let range = compute_timeline_render_range_for_delivery(&timeline, &delivery)
        .expect("exact cadence conversion");

    assert_eq!(range.total_frames, 30);
    assert_eq!(range.evaluation_frame(0), Ok(0));
    assert_eq!(range.evaluation_frame(1), Ok(0));
    assert_eq!(range.evaluation_frame(2), Ok(1));
    assert_eq!(range.evaluation_frame(29), Ok(23));
    assert_eq!(
        range.time_range().expect("exact range").duration,
        tt(24, tb)
    );
}

#[test]
fn timeline_render_range_preserves_marked_source_offset_across_cadences() {
    let mut seq = Sequence::new("offset-cadence-conversion");
    seq.settings.frame_rate = Rational::FPS_25;
    let tb = seq.time_base();
    let clip = Clip::new(AssetId::new(), tt(0, tb), tt(200, tb)).expect("valid clip");
    seq.video_tracks[0].add_clip(clip).expect("add clip");
    seq.in_point = Some(tt(40, tb));
    seq.out_point = Some(tt(99, tb));
    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Eight,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p",
    );
    delivery.frame_rate = Rational::FPS_30;

    let range = compute_timeline_render_range_for_delivery(&timeline, &delivery)
        .expect("offset cadence conversion");

    assert_eq!(range.total_frames, 72);
    assert_eq!(range.evaluation_frame(0), Ok(40));
    assert_eq!(range.evaluation_frame(1), Ok(40));
    assert_eq!(range.evaluation_frame(71), Ok(99));
}

#[test]
fn export_visual_preflight_follows_only_selected_nested_frame_closure() {
    let mut child = Sequence::new("preflight child");
    let child_time_base = child.time_base();
    child.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::BLACK,
                tt(0, child_time_base),
                tt(10, child_time_base),
            )
            .expect("safe child Clip"),
        )
        .expect("add safe child Clip");
    let mut blocked = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::WHITE,
        tt(20, child_time_base),
        tt(10, child_time_base),
    )
    .expect("blocked child Clip");
    let blocked_id = blocked.id;
    blocked.add_effect_node(mondrian_effects::EffectNode::new(
        mondrian_effects::EffectType::External("vendor.missing.child.effect".to_owned()),
    ));
    child.video_tracks[0].add_clip(blocked).expect("add blocked child Clip");

    let mut root = Sequence::new("preflight root");
    let root_time_base = root.time_base();
    root.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(
                child.id,
                tt(0, root_time_base),
                tt(30, root_time_base),
                None,
            )
            .expect("nested Clip"),
        )
        .expect("add nested Clip");
    let mut timeline = TimelineExportSnapshot {
        sequence: root,
        sequences: vec![child],
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 10 },
    };
    let cancel = ExecutionCancellationToken::new();
    let execution_gate = open_execution_gate();
    let mut session = ExportVisualRenderSession::default();
    let safe_range = compute_timeline_render_range(&timeline).expect("safe export range");
    let safe_result = preflight_timeline_visual_range(
        &timeline,
        safe_range,
        &cancel,
        &execution_gate,
        &mut session,
    );
    assert!(
        safe_result.is_ok(),
        "range outside child blocker must preflight: {safe_result:?}"
    );

    timeline.range = TimelineExportRange::WorkArea { start_frame: 20, end_frame_exclusive: 21 };
    let blocked_range = compute_timeline_render_range(&timeline).expect("blocked export range");
    let result = preflight_timeline_visual_range(
        &timeline,
        blocked_range,
        &cancel,
        &execution_gate,
        &mut session,
    );
    let Err(JobExecutionResult::Failed(reason)) = result else {
        panic!("reachable child blocker must fail export visual preflight");
    };
    assert!(reason.contains(&blocked_id.to_string()), "{reason}");
}

#[test]
fn export_visual_preflight_ignores_unavailable_transition_outside_range() {
    let mut sequence = Sequence::new("range-scoped Transition preflight");
    let time_base = sequence.time_base();
    sequence.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::BLACK,
                tt(0, time_base),
                tt(10, time_base),
            )
            .expect("safe Clip"),
        )
        .expect("add safe Clip");
    let left = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::BLACK,
        tt(20, time_base),
        tt(10, time_base),
    )
    .expect("left Clip");
    let right = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::WHITE,
        tt(30, time_base),
        tt(10, time_base),
    )
    .expect("right Clip");
    let (left_id, right_id) = (left.id, right.id);
    sequence.video_tracks[0].add_clip(left).expect("add left Clip");
    sequence.video_tracks[0].add_clip(right).expect("add right Clip");
    let mut transition = mondrian_timeline::VideoTransition::cross_dissolve(
        left_id,
        right_id,
        mondrian_core::TimelineTimeRange::new(tt(28, time_base), tt(4, time_base))
            .expect("Transition range"),
    );
    transition.transition_type = mondrian_timeline::VideoTransitionType::External {
        definition_id: "vendor.missing.transition".to_owned(),
    };
    let transition_id = transition.id;
    sequence.video_transitions.push(transition);

    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 10 },
    };
    let cancel = ExecutionCancellationToken::new();
    let execution_gate = open_execution_gate();
    let mut session = ExportVisualRenderSession::default();
    let safe_range = compute_timeline_render_range(&timeline).expect("safe range");
    assert!(
        preflight_timeline_visual_range(
            &timeline,
            safe_range,
            &cancel,
            &execution_gate,
            &mut session,
        )
        .is_ok(),
        "range before unavailable Transition must preflight"
    );

    timeline.range = TimelineExportRange::WorkArea { start_frame: 29, end_frame_exclusive: 30 };
    let blocked_range = compute_timeline_render_range(&timeline).expect("blocked range");
    let result = preflight_timeline_visual_range(
        &timeline,
        blocked_range,
        &cancel,
        &execution_gate,
        &mut session,
    );
    let Err(JobExecutionResult::Failed(reason)) = result else {
        panic!("reachable unavailable Transition must fail export visual preflight");
    };
    assert!(reason.contains(&transition_id.to_string()), "{reason}");
}

#[test]
fn export_visual_preflight_does_not_prepare_unrelated_sequence() {
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectDeterminism,
        EffectExecutionContract, EffectExecutionModes, EffectGraphTopology, EffectNode,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
        EffectType,
    };

    let evaluations = Arc::new(AtomicUsize::new(0));
    let evaluations_for_builder = Arc::clone(&evaluations);
    let effect_type = EffectType::External(format!(
        "test.export.preflight.unrelated.{}",
        AssetId::new()
    ));
    register_effect_definition(
        EffectDefinition::new(
            effect_type.key(),
            "Unrelated Sequence probe",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_graph_builder(Arc::new(move |_, _, _| {
            evaluations_for_builder.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })),
    )
    .expect("register unrelated Sequence probe");

    let mut root = Sequence::new("selected root");
    let root_time_base = root.time_base();
    root.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::BLACK,
                tt(0, root_time_base),
                tt(10, root_time_base),
            )
            .expect("root solid"),
        )
        .expect("add root solid");

    let mut unrelated = Sequence::new("unrelated Sequence");
    let unrelated_time_base = unrelated.time_base();
    let mut unrelated_clip = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::WHITE,
        tt(0, unrelated_time_base),
        tt(10, unrelated_time_base),
    )
    .expect("unrelated solid");
    unrelated_clip.add_effect_node(EffectNode::new(effect_type));
    unrelated.video_tracks[0].add_clip(unrelated_clip).expect("add unrelated solid");

    let timeline = TimelineExportSnapshot {
        sequence: root,
        sequences: vec![unrelated],
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 1 },
    };
    let range = compute_timeline_render_range(&timeline).expect("selected range");
    let execution_gate = open_execution_gate();
    let mut session = ExportVisualRenderSession::default();
    assert!(
        preflight_timeline_visual_range(
            &timeline,
            range,
            &ExecutionCancellationToken::new(),
            &execution_gate,
            &mut session,
        )
        .is_ok(),
        "selected range must preflight"
    );
    assert_eq!(
        evaluations.load(Ordering::SeqCst),
        0,
        "the range-local capture must not bind Effects from an unrelated Sequence"
    );
}

#[test]
fn admitted_visual_snapshot_survives_live_definition_replacement() {
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectDeterminism,
        EffectExecutionContract, EffectExecutionModes, EffectGraphTopology, EffectNode,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
        EffectTemporalSpan, EffectType,
    };

    let first_builds = Arc::new(AtomicUsize::new(0));
    let first_builds_for_definition = Arc::clone(&first_builds);
    let replacement_builds = Arc::new(AtomicUsize::new(0));
    let replacement_builds_for_definition = Arc::clone(&replacement_builds);
    let effect_type =
        EffectType::External(format!("test.export.frozen-definition.{}", AssetId::new()));
    let definition = |temporal_input, builder: mondrian_effects::EffectGraphBuilder| {
        EffectDefinition::new(
            effect_type.key(),
            "Frozen export definition",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_graph_builder(builder)
    };
    register_effect_definition(definition(
        EffectTemporalInputExtent::CURRENT_FRAME,
        Arc::new(move |_, _, _| {
            first_builds_for_definition.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    ))
    .expect("register admitted definition");

    let mut sequence = Sequence::new("frozen visual definition");
    sequence.video_tracks.clear();
    let time_base = sequence.time_base();
    let outside_asset = AssetId::new();
    let selected_asset = AssetId::new();
    let mut child = Sequence::new("frozen definition child");
    child.video_tracks.clear();
    let child_time_base = child.time_base();
    let mut child_track = Track::new_video("V1");
    child_track
        .add_clip(
            Clip::new(
                outside_asset,
                tt(0, child_time_base),
                tt(5, child_time_base),
            )
            .expect("outside child Clip"),
        )
        .expect("add outside child Clip");
    child_track
        .add_clip(
            Clip::new(
                selected_asset,
                tt(10, child_time_base),
                tt(5, child_time_base),
            )
            .expect("selected child Clip"),
        )
        .expect("add selected child Clip");
    child.video_tracks.push(child_track);
    let mut track = Track::new_video("V1");
    let mut nested = Clip::new_nested_sequence(
        child.id,
        tt(0, time_base),
        tt(15, time_base),
        Some("child".to_owned()),
    )
    .expect("nested Clip");
    nested.add_effect_node(EffectNode::new(effect_type.clone()));
    track.add_clip(nested).expect("add nested Clip");
    sequence.video_tracks.push(track);
    let range = TimelineExportRange::WorkArea { start_frame: 10, end_frame_exclusive: 11 };

    let admitted = crate::prepare_timeline_export_dependencies(
        &sequence,
        std::slice::from_ref(&child),
        range,
        false,
    )
    .expect("capture admitted visual closure");
    assert!(admitted.media_components().contains_key(&selected_asset));
    assert!(!admitted.media_components().contains_key(&outside_asset));
    assert_eq!(first_builds.load(Ordering::SeqCst), 1);
    let admitted_program = admitted
        .execution_snapshot()
        .visual()
        .program(sequence.id, sequence.revision)
        .expect("admitted root Program");

    register_effect_definition(definition(
        EffectTemporalInputExtent {
            past: EffectTemporalSpan::Finite(tt(10, time_base)),
            future: EffectTemporalSpan::None,
        },
        Arc::new(move |_, _, _| {
            replacement_builds_for_definition.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    ))
    .expect("replace live definition");
    let live = crate::prepare_timeline_export_dependencies(
        &sequence,
        std::slice::from_ref(&child),
        range,
        false,
    )
    .expect("capture replacement visual closure");
    assert!(
        live.media_components().contains_key(&outside_asset),
        "replacement temporal extent must prove that live reinterpretation differs"
    );
    let replacement_build_count = replacement_builds.load(Ordering::SeqCst);
    assert!(replacement_build_count > 0);

    let mut admitted_execution = admitted.execution_snapshot().clone();
    admitted_execution
        .visual_mut()
        .install_title_fonts(mondrian_renderer::PreparedBasicTitleFontSet::default())
        .expect("seal empty title-font closure");
    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: vec![child],
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: Some(admitted_execution),
        range,
    };
    let mut session = ExportVisualRenderSession::for_execution_generation(
        0,
        service::ExportExecutionResourcePolicy::default(),
        timeline
            .prepared_execution
            .as_ref()
            .expect("frozen execution snapshot")
            .visual(),
    )
    .expect("install admitted Programs");
    let worker_program =
        session.prepare_program(&timeline.sequence).expect("worker frozen Program");
    assert!(Arc::ptr_eq(&worker_program, &admitted_program));
    assert_eq!(
        replacement_builds.load(Ordering::SeqCst),
        replacement_build_count,
        "worker must not rebuild from the replacement registry definition"
    );
    let diagnostic_assets = export_media_diagnostic_set(&timeline)
        .expect("frozen diagnostic identities")
        .asset_ids;
    assert_eq!(diagnostic_assets.as_ref(), &[selected_asset]);

    timeline.prepared_execution = Some(live.execution_snapshot().clone());
    assert!(
        export_media_diagnostic_set(&timeline)
            .expect("replacement diagnostic identities")
            .asset_ids
            .contains(&outside_asset),
        "control snapshot must expose replacement temporal reachability"
    );
}

#[test]
fn export_visual_preflight_rejects_dynamic_identity_execution_before_rendering() {
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectDeterminism,
        EffectExecutionContract, EffectExecutionModes, EffectGraphTopology, EffectNode,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
        EffectType,
    };

    let effect_type = EffectType::External(format!(
        "test.export.preflight.stateful_identity.{}",
        AssetId::new()
    ));
    register_effect_definition(
        EffectDefinition::new(
            effect_type.key(),
            "Stateful identity",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::StatefulSequential,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::ContinuitySession,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_graph_builder(Arc::new(|_, _, _| Ok(()))),
    )
    .expect("register stateful identity");

    let mut sequence = Sequence::new("dynamic execution preflight");
    let time_base = sequence.time_base();
    let mut blocked = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::BLACK,
        tt(20, time_base),
        tt(10, time_base),
    )
    .expect("blocked Clip");
    blocked.add_effect_node(EffectNode::new(effect_type));
    sequence.video_tracks[0].add_clip(blocked).expect("add blocked Clip");
    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 10 },
    };
    let cancel = ExecutionCancellationToken::new();
    let execution_gate = open_execution_gate();
    let mut session = ExportVisualRenderSession::default();
    let safe_range = compute_timeline_render_range(&timeline).expect("safe range");
    assert!(
        preflight_timeline_visual_range(
            &timeline,
            safe_range,
            &cancel,
            &execution_gate,
            &mut session,
        )
        .is_ok(),
        "unreached dynamic execution obligation must not block a selected range"
    );

    timeline.range = TimelineExportRange::WorkArea { start_frame: 20, end_frame_exclusive: 21 };
    let blocked_range = compute_timeline_render_range(&timeline).expect("blocked range");
    let Err(JobExecutionResult::Failed(reason)) = preflight_timeline_visual_range(
        &timeline,
        blocked_range,
        &cancel,
        &execution_gate,
        &mut session,
    ) else {
        panic!("reachable stateful identity must fail CPU single-frame admission");
    };
    assert!(
        reason.contains("current export compositor"),
        "unexpected preflight diagnostic: {reason}"
    );
}

#[test]
fn ten_bit_export_preflight_rejects_u8_only_working_composite() {
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectDeterminism,
        EffectExecutionContract, EffectExecutionModes, EffectGraphTopology, EffectNode,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
        EffectType,
    };

    let effect_type = EffectType::External(format!(
        "test.export.preflight.u8_only_identity.{}",
        AssetId::new()
    ));
    register_effect_definition(
        EffectDefinition::new(
            effect_type.key(),
            "U8-only identity",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_U8,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_graph_builder(Arc::new(|_, _, _| Ok(()))),
    )
    .expect("register U8-only identity");

    let mut sequence = Sequence::new("ten-bit U8 working-composite rejection");
    sequence.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    let time_base = sequence.time_base();
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::BLACK,
        tt(0, time_base),
        tt(1, time_base),
    )
    .expect("solid Clip");
    clip.add_effect_node(EffectNode::new(effect_type));
    sequence.video_tracks[0].add_clip(clip).expect("add solid Clip");
    let timeline = TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 1 },
    };

    let range = compute_timeline_render_range(&timeline).expect("selected range");
    let result = preflight_timeline_visual_range(
        &timeline,
        range,
        &ExecutionCancellationToken::new(),
        &open_execution_gate(),
        &mut ExportVisualRenderSession::default(),
    );
    let Err(JobExecutionResult::Failed(reason)) = result else {
        panic!("ten-bit export must fail before an implicit RGBA8 working composite");
    };
    assert!(
        reason.contains("ExecutionModeNotAdmitted") && reason.contains("Float32"),
        "unexpected high-precision rejection: {reason}"
    );
}

#[test]
fn export_visual_preflight_evaluates_animated_builders_before_audio_or_encoder_work() {
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectDeterminism,
        EffectExecutionContract, EffectExecutionModes, EffectGraphTopology, EffectNode,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
        EffectType,
    };

    let effect_type = EffectType::External(format!(
        "test.export.preflight.dynamic_panic.{}",
        AssetId::new()
    ));
    register_effect_definition(
        EffectDefinition::new(
            effect_type.key(),
            "Dynamic builder failure",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_graph_builder(Arc::new(|_, context, _| {
            if context.time != TimelineTime::ZERO {
                panic!("intentional dynamic builder failure");
            }
            Ok(())
        })),
    )
    .expect("register dynamic builder");

    let mut sequence = Sequence::new("dynamic builder preflight");
    let time_base = sequence.time_base();
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::BLACK,
        tt(0, time_base),
        tt(10, time_base),
    )
    .expect("dynamic Clip");
    clip.add_effect_node(EffectNode::new(effect_type));
    sequence.video_tracks[0].add_clip(clip).expect("add dynamic Clip");
    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 1 },
    };
    let cancel = ExecutionCancellationToken::new();
    let execution_gate = open_execution_gate();
    let mut session = ExportVisualRenderSession::default();
    let zero_range = compute_timeline_render_range(&timeline).expect("frame-zero range");
    assert!(
        preflight_timeline_visual_range(
            &timeline,
            zero_range,
            &cancel,
            &execution_gate,
            &mut session,
        )
        .is_ok(),
        "the canonical zero-time graph is valid"
    );

    timeline.range = TimelineExportRange::WorkArea { start_frame: 1, end_frame_exclusive: 2 };
    let dynamic_range = compute_timeline_render_range(&timeline).expect("dynamic range");
    let Err(JobExecutionResult::Failed(reason)) = preflight_timeline_visual_range(
        &timeline,
        dynamic_range,
        &cancel,
        &execution_gate,
        &mut session,
    ) else {
        panic!("animated builder panic must fail visual preflight");
    };
    assert!(
        reason.contains("visual evaluation failed")
            && reason.contains("Effect evaluation failed")
            && reason.contains("panicked"),
        "unexpected preflight diagnostic: {reason}"
    );
}

#[test]
fn export_render_readmits_dynamic_plan_before_media_resolution() {
    use mondrian_effects::{
        register_effect_definition, EffectColorDomain, EffectColorDomainContract, EffectDefinition,
        EffectDeterminism, EffectExecutionContract, EffectExecutionModes, EffectGraphTopology,
        EffectNode, EffectRenderOp, EffectResourceLifetime, EffectRoiPropagation, EffectStateModel,
        EffectTemporalInputExtent, EffectType,
    };

    let evaluations = Arc::new(AtomicUsize::new(0));
    let evaluations_for_builder = Arc::clone(&evaluations);
    let emit_blocked_domain = Arc::new(AtomicBool::new(false));
    let emit_blocked_domain_for_builder = Arc::clone(&emit_blocked_domain);
    let effect_type = EffectType::External(format!(
        "test.export.render.dynamic_readmission.{}",
        AssetId::new()
    ));
    register_effect_definition(
        EffectDefinition::new(
            effect_type.key(),
            "Dynamic readmission probe",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_graph_builder(Arc::new(move |_, _, graph| {
            let operation = EffectRenderOp::ColorAdjust {
                exposure: 0.0,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: WorkingColorSpace::LinearRec709,
            };
            evaluations_for_builder.fetch_add(1, Ordering::SeqCst);
            if !emit_blocked_domain_for_builder.load(Ordering::SeqCst) {
                graph.append_unary(operation);
            } else {
                graph.append_unary_in_domain(
                    operation,
                    EffectColorDomainContract::preserving(EffectColorDomain::Data),
                );
            }
            Ok(())
        })),
    )
    .expect("register dynamic readmission probe");

    let asset_id = AssetId::new();
    let mut sequence = Sequence::new("dynamic render readmission");
    let time_base = sequence.time_base();
    let mut clip = Clip::new(asset_id, tt(0, time_base), tt(10, time_base)).expect("media Clip");
    clip.add_effect_node(EffectNode::new(effect_type));
    sequence.video_tracks[0].add_clip(clip).expect("add media Clip");
    let timeline = TimelineExportSnapshot {
        sequence,
        sequences: Vec::new(),
        // Deliberately absent: reaching media resolution would fail with a
        // different diagnostic and prove admission happened too late.
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::WorkArea { start_frame: 1, end_frame_exclusive: 2 },
    };
    let range = compute_timeline_render_range(&timeline).expect("single-frame range");
    let execution_gate = open_execution_gate();
    let mut session = ExportVisualRenderSession::default();
    preflight_timeline_visual_range(
        &timeline,
        range,
        &ExecutionCancellationToken::new(),
        &execution_gate,
        &mut session,
    )
    .expect("first dynamic graph is admitted");
    let preflight_evaluations = evaluations.load(Ordering::SeqCst);
    assert!(
        preflight_evaluations >= 2,
        "preparation and selected-frame preflight must both evaluate the dynamic graph"
    );
    emit_blocked_domain.store(true, Ordering::SeqCst);

    let color_context = timeline
        .sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .expect("valid test context");
    let mut canvas = Vec::new();
    let error = render_timeline_frame_into_with_session(
        &timeline,
        1,
        16,
        16,
        ExportAlphaMode::FlattenBlack,
        color_context,
        ExportDeliveryPixelContract::unmodified(ExportFrameContract::EncodedRgba8Unorm),
        &mut canvas,
        None,
        None,
        None,
        None,
        &mut session,
    )
    .expect_err("changed dynamic graph must be re-admitted");
    assert!(
        error.contains("cannot enter the current export compositor"),
        "unexpected render diagnostic: {error}"
    );
    assert!(
        !error.contains("缺少素材依赖"),
        "media resolution ran before dynamic-plan admission: {error}"
    );
    assert!(
        evaluations.load(Ordering::SeqCst) > preflight_evaluations,
        "render must re-evaluate the pinned dynamic program before media resolution"
    );
}

#[test]
fn export_input_color_resolution_counts_for_frame_tracks_media_sources() {
    let mut seq = Sequence::new("export-input-color-counts");
    seq.settings.color.working_color_space = WorkingColorSpace::LinearRec2020;
    seq.settings.color.input.missing_metadata_policy = MissingColorMetadataPolicy::AssumeRec709;
    let tb = seq.time_base();
    let detected_id = AssetId::new();
    let override_id = AssetId::new();
    let missing_id = AssetId::new();
    let data_id = AssetId::new();

    seq.video_tracks[0]
        .add_clip(Clip::new(detected_id, tt(0, tb), tt(10, tb)).expect("valid clip"))
        .expect("add detected clip");
    for (name, asset_id) in [
        ("override", override_id),
        ("missing", missing_id),
        ("data", data_id),
    ] {
        let mut track = Track::new_video(name);
        track
            .add_clip(Clip::new(asset_id, tt(0, tb), tt(10, tb)).expect("valid clip"))
            .expect("add clip");
        seq.video_tracks.push(track);
    }

    let mut timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };
    timeline.media.insert(
        detected_id,
        test_media_dependency(
            PathBuf::from("detected.mov"),
            Some(ColorSpace::Srgb),
            AssetMediaInterpretation::default(),
            None,
        ),
    );
    timeline.media.insert(
        override_id,
        test_media_dependency(
            PathBuf::from("override.mov"),
            None,
            AssetMediaInterpretation {
                color: MediaColorInterpretation::Override {
                    color_space: ColorSpace::SonySLog3SGamut3Cine,
                },
                ..AssetMediaInterpretation::default()
            },
            None,
        ),
    );
    timeline.media.insert(
        missing_id,
        test_media_dependency(
            PathBuf::from("missing.mov"),
            None,
            AssetMediaInterpretation::default(),
            None,
        ),
    );
    timeline.media.insert(
        data_id,
        test_media_dependency(
            PathBuf::from("data.exr"),
            None,
            AssetMediaInterpretation {
                payload: AssetColorPayload::NonColorData,
                ..AssetMediaInterpretation::default()
            },
            None,
        ),
    );

    let counts = export_input_color_resolution_counts_for_frame(&timeline, 0)
        .expect("collect export color source counts");

    assert_eq!(counts.total(), 4);
    assert_eq!(
        counts.count(InputColorResolutionSource::DetectedMetadata),
        1
    );
    assert_eq!(counts.count(InputColorResolutionSource::Override), 1);
    assert_eq!(
        counts.count(InputColorResolutionSource::MissingPolicyAssumeRec709),
        1
    );
    assert_eq!(counts.count(InputColorResolutionSource::DataTexture), 1);
}

#[test]
fn export_input_range_honors_asset_override_over_probe_diagnostic() {
    let asset_id = AssetId::new();
    let mut timeline = timeline_input_with_output_color(ColorSpace::Srgb);
    let mut diagnostic = test_color_diagnostic(
        mondrian_media::VideoColorSpaceSource::Metadata,
        mondrian_media::VideoColorDetectionMethod::CicpTags,
        None,
    );
    diagnostic.color_range = DecodedVideoRange::Limited;
    timeline.media.insert(
        asset_id,
        test_media_dependency(
            PathBuf::from("range.mov"),
            None,
            AssetMediaInterpretation::default(),
            Some(diagnostic),
        ),
    );
    let interpretation = AssetMediaInterpretation {
        range: MediaRangeInterpretation::Override { range: MediaSignalRange::Full },
        ..AssetMediaInterpretation::default()
    };

    assert_eq!(
        resolve_export_input_video_range(&timeline.media, asset_id, interpretation),
        DecodedVideoRangeContract::OverrideFull
    );
    assert_eq!(
        resolve_export_input_video_range(
            &timeline.media,
            asset_id,
            AssetMediaInterpretation::default()
        ),
        DecodedVideoRangeContract::Automatic { probed_range: DecodedVideoRange::Limited }
    );
}

#[test]
fn admitted_audio_demand_preserves_mute_and_visibility_semantics() {
    let mut seq = Sequence::new("audio-range-test");
    let tb = seq.time_base();
    let asset_id = AssetId::new();
    let clip = Clip::new(asset_id, tt(25, tb), tt(20, tb)).expect("valid clip");
    let track_id = seq.audio_tracks[0].id;
    seq.add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
        .expect("add audio clip");
    seq.in_point = Some(tt(30, tb));
    seq.out_point = Some(tt(40, tb));
    let demand = |sequence: &Sequence| {
        crate::prepare_timeline_export_dependencies(
            sequence,
            &[],
            TimelineExportRange::SequenceInOut,
            true,
        )
        .expect("prepare exact audio closure")
        .execution_snapshot()
        .audio()
        .expect("audio evidence")
        .execution_demand()
    };

    assert!(demand(&seq).requires_execution());
    seq.audio_tracks[0].is_muted = true;
    assert!(
        !demand(&seq).requires_execution(),
        "a muted post-mute source is proven silent"
    );
    seq.audio_tracks[0].is_muted = false;
    seq.audio_tracks[0].is_visible = false;
    assert!(
        demand(&seq).requires_execution(),
        "audio Track UI visibility must not gate Program signal"
    );
}

#[test]
fn admitted_audio_demand_retains_muted_pre_mute_send_and_processor_only_bus() {
    let mut sequence = Sequence::new("muted pre-mute Export demand");
    let time_base = sequence.time_base();
    let track_id = sequence.audio_tracks[0].id;
    sequence
        .add_media_audio_clip(
            track_id,
            Clip::new(AssetId::new(), tt(0, time_base), tt(10, time_base)).expect("audio Clip"),
            AudioSourceComponentId::primary(),
        )
        .expect("add audio Clip");
    sequence.audio_tracks[0].is_muted = true;
    sequence.audio_program.routes[0].source = mondrian_timeline::AudioRouteSource::Track {
        track_id,
        port: mondrian_timeline::AudioChannelStripOutputPort::PreFader,
    };
    let pre_mute = crate::prepare_timeline_export_dependencies(
        &sequence,
        &[],
        TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 10 },
        true,
    )
    .expect("prepare pre-mute Export closure");
    assert!(
        pre_mute
            .execution_snapshot()
            .audio()
            .expect("pre-mute audio evidence")
            .execution_demand()
            .requires_execution(),
        "a muted Track's selected pre-mute Route still requires canonical execution"
    );

    let mut processor_only = Sequence::new("processor-only Bus Export demand");
    let output_id = processor_only.audio_program.outputs[0].id;
    let bus_id = mondrian_core::MixBusId::new();
    let mut strip = mondrian_timeline::AudioChannelStrip::default();
    strip.pre_fader.processors.push(mondrian_timeline::AudioProcessorInstance {
        id: mondrian_core::AudioProcessorInstanceId::new(),
        definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
            plugin_id: "test.mondrian.generator-capable".to_owned(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: None,
        },
        bypassed: false,
        parameters: Default::default(),
        opaque_state: None,
    });
    processor_only.audio_program.buses.push(mondrian_timeline::AudioMixBus {
        id: bus_id,
        name: "Generator-capable Bus".to_owned(),
        strip,
    });
    processor_only.audio_program.routes.push(mondrian_timeline::AudioRoute::new(
        mondrian_timeline::AudioRouteSource::Bus {
            bus_id,
            port: mondrian_timeline::AudioChannelStripOutputPort::PreFader,
        },
        mondrian_timeline::AudioRouteDestination::Output(output_id),
    ));
    let bus = crate::prepare_timeline_export_dependencies(
        &processor_only,
        &[],
        TimelineExportRange::EntireSequence,
        true,
    )
    .expect("prepare processor-only Bus closure");
    let audio = bus.execution_snapshot().audio().expect("processor-only audio evidence");
    assert!(audio.media_components().is_empty());
    assert!(
            audio.execution_demand().requires_execution(),
            "empty media reachability cannot authorize silence when a selected processor may generate signal or tail"
        );
}

#[test]
fn export_audio_resolver_accepts_frozen_non_primary_stream_binding() {
    let source = tempfile::NamedTempFile::new().expect("temporary audio source");
    let asset_id = AssetId::new();
    let component_id = AudioSourceComponentId::new();
    let fingerprint = MediaFileFingerprint::capture(source.path());
    let mut dependency = test_media_dependency(
        source.path().to_path_buf(),
        None,
        AssetMediaInterpretation::default(),
        None,
    );
    dependency.audio_components.insert(
        component_id,
        mondrian_media::AudioSourceSelection::new(
            3,
            mondrian_media::info::ChannelLayout::Stereo,
            fingerprint,
        ),
    );
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    timeline.media.insert(asset_id, dependency);
    let cache = Arc::new(AudioSourceCache::new(48_000));
    let resolver = ExportAudioMediaResolver { timeline: &timeline, cache };

    assert!(resolver.resolve(asset_id, component_id, 48_000,).is_ok());
    assert!(resolver.resolve(asset_id, AudioSourceComponentId::new(), 48_000,).is_err());
}

#[test]
fn export_audio_prepare_uses_the_queue_selected_processor_resolver() {
    struct RejectingProcessorResolver;

    impl AudioProcessorResolver for RejectingProcessorResolver {
        fn prepare(
            &self,
            _request: mondrian_audio::AudioProcessorPrepareRequest<'_>,
        ) -> Result<
            Arc<dyn mondrian_audio::AudioProcessorFactory>,
            mondrian_audio::AudioProcessorHostError,
        > {
            Err(mondrian_audio::AudioProcessorHostError::Unavailable(
                "selected export resolver reached".to_owned(),
            ))
        }
    }

    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    timeline.range = TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 10 };
    timeline.sequence.audio_program.outputs[0].strip.pre_fader.processors.push(
        mondrian_timeline::AudioProcessorInstance {
            id: mondrian_core::AudioProcessorInstanceId::new(),
            definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
                plugin_id: "org.example.export-test".to_owned(),
                schema_version: 1,
                audio_port_config: None,
                binary_sha256: None,
            },
            bypassed: false,
            parameters: Default::default(),
            opaque_state: None,
        },
    );
    refresh_test_execution_snapshot(&mut timeline, true);
    let prepared = timeline
        .prepared_execution()
        .and_then(|snapshot| snapshot.audio())
        .and_then(|audio| audio.outputs().next())
        .expect("frozen audio output");
    let range = compute_timeline_render_range(&timeline).expect("selected range");
    let result = prepare_timeline_audio_delivery(
        &timeline,
        prepared,
        range,
        48_000,
        AudioChannelLayout::Stereo,
        &Arc::new(AudioSourceCache::new(48_000)),
        service::ExportExecutionResourcePolicy::default().audio_runtime_grant,
        &RejectingProcessorResolver,
        None,
    );
    assert!(matches!(result, Err(detail) if detail.contains("selected export resolver reached")));
}

#[test]
#[ignore = "requires MONDRIAN_CLAP_TEST_HELPER, MONDRIAN_CLAP_TEST_PLUGIN, and FFmpeg"]
fn export_audio_delivery_executes_installed_clap_on_nonzero_pcm() {
    use mondrian_audio::{
        DiscoveredClapAudioProcessorSpecResolver, IsolatedAudioProcessorResolver,
    };

    assert!(
        ffmpeg_is_available_for_test(),
        "FFmpeg is required for real CLAP export qualification"
    );
    let helper = std::env::var_os("MONDRIAN_CLAP_TEST_HELPER")
        .map(PathBuf::from)
        .expect("built Mondrian helper executable");
    let plugin = std::env::var_os("MONDRIAN_CLAP_TEST_PLUGIN")
        .map(PathBuf::from)
        .expect("installed Clack gain plugin");
    let installed = DiscoveredClapAudioProcessorSpecResolver::discover(helper, [plugin])
        .expect("discover installed CLAP");
    let plugin_id = installed.descriptors()[0].plugin_id.clone();
    let instance = installed
        .create_instance(
            &plugin_id,
            reference_plugin_export_contract(),
            Some(0.5_f32.to_le_bytes().to_vec()),
        )
        .expect("capture pinned installed instance");
    let resolver = IsolatedAudioProcessorResolver::new(Arc::new(installed));
    assert_reference_export_gain(instance, &resolver);
}

#[test]
#[ignore = "requires MONDRIAN_VST3_TEST_HELPER, MONDRIAN_VST3_TEST_PLUGIN, and FFmpeg"]
fn export_audio_delivery_executes_installed_vst3_on_nonzero_pcm() {
    use mondrian_audio::{
        DiscoveredVst3AudioProcessorSpecResolver, IsolatedAudioProcessorResolver,
    };

    assert!(
        ffmpeg_is_available_for_test(),
        "FFmpeg is required for real VST3 export"
    );
    let helper = std::env::var_os("MONDRIAN_VST3_TEST_HELPER")
        .map(PathBuf::from)
        .expect("built Mondrian helper executable");
    let plugin = std::env::var_os("MONDRIAN_VST3_TEST_PLUGIN")
        .map(PathBuf::from)
        .expect("VST3 Gain reference file or bundle");
    let installed = DiscoveredVst3AudioProcessorSpecResolver::discover(helper, [plugin])
        .expect("discover VST3 Gain");
    let class_id = installed.descriptors()[0].class_id.clone();
    let mut instance = installed
        .create_instance(&class_id, reference_plugin_export_contract(), None)
        .expect("capture pinned VST3 instance");
    let id = instance.parameters.keys().next().cloned().expect("Gain parameter ID");
    instance
        .parameters
        .get_mut(&id)
        .expect("Gain parameter")
        .set_automation(mondrian_core::ExactAutomationCurve::new(id, 0.5).expect("Gain curve"))
        .expect("set Gain curve");
    let resolver = IsolatedAudioProcessorResolver::new(Arc::new(installed));
    assert_reference_export_gain(instance, &resolver);
}

fn reference_plugin_export_contract() -> AudioRenderContract {
    AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: 16_384,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    }
}

fn assert_reference_export_gain(
    instance: mondrian_timeline::AudioProcessorInstance,
    resolver: &dyn AudioProcessorResolver,
) {
    let directory = tempfile::tempdir().expect("temporary source directory");
    let source_path = directory.path().join("constant-stereo.wav");
    let sample_rate = 48_000_u32;
    let frames = sample_rate as usize;
    let data_bytes = u32::try_from(frames * 2 * 4).expect("short WAV payload");
    let mut wave = BufWriter::new(std::fs::File::create(&source_path).expect("create WAV"));
    wave.write_all(b"RIFF").expect("RIFF");
    wave.write_all(&(36_u32 + data_bytes).to_le_bytes()).expect("RIFF extent");
    wave.write_all(b"WAVEfmt ").expect("WAVE format");
    wave.write_all(&16_u32.to_le_bytes()).expect("format extent");
    wave.write_all(&3_u16.to_le_bytes()).expect("IEEE Float");
    wave.write_all(&2_u16.to_le_bytes()).expect("stereo");
    wave.write_all(&sample_rate.to_le_bytes()).expect("sample rate");
    wave.write_all(&(sample_rate * 8).to_le_bytes()).expect("byte rate");
    wave.write_all(&8_u16.to_le_bytes()).expect("block align");
    wave.write_all(&32_u16.to_le_bytes()).expect("sample bits");
    wave.write_all(b"data").expect("data");
    wave.write_all(&data_bytes.to_le_bytes()).expect("data extent");
    for _ in 0..frames {
        wave.write_all(&0.25_f32.to_le_bytes()).expect("left sample");
        wave.write_all(&(-0.25_f32).to_le_bytes()).expect("right sample");
    }
    wave.flush().expect("complete WAV source");
    drop(wave);

    let asset_id = AssetId::new();
    let component_id = AudioSourceComponentId::primary();
    let mut timeline = timeline_input_with_output_color(ColorSpace::Rec709);
    timeline.sequence.settings.audio_sample_rate = sample_rate;
    timeline.sequence.settings.audio_channel_layout = AudioChannelLayout::Stereo;
    timeline.range = TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 1 };
    let track_id = timeline.sequence.audio_tracks[0].id;
    timeline
        .sequence
        .add_media_audio_clip(
            track_id,
            Clip::new(asset_id, TimelineTime::ZERO, TimelineTime::ONE).expect("source Clip"),
            component_id,
        )
        .expect("add source Clip");
    timeline.sequence.audio_program.outputs[0]
        .strip
        .pre_fader
        .processors
        .push(instance);
    let mut dependency = test_media_dependency(
        source_path.clone(),
        None,
        AssetMediaInterpretation::default(),
        None,
    );
    dependency.audio_components.insert(
        component_id,
        mondrian_media::AudioSourceSelection::new(
            0,
            mondrian_media::info::ChannelLayout::Stereo,
            MediaFileFingerprint::capture(&source_path),
        ),
    );
    timeline.media.insert(asset_id, dependency);
    refresh_test_execution_snapshot(&mut timeline, true);
    let prepared = timeline
        .prepared_execution()
        .and_then(|snapshot| snapshot.audio())
        .and_then(|audio| audio.outputs().next())
        .expect("prepared audio output");
    let range = compute_timeline_render_range(&timeline).expect("export range");
    let mut delivery = prepare_timeline_audio_delivery(
        &timeline,
        prepared,
        range,
        sample_rate,
        AudioChannelLayout::Stereo,
        &Arc::new(AudioSourceCache::new(sample_rate)),
        service::ExportExecutionResourcePolicy::default().audio_runtime_grant,
        resolver,
        None,
    )
    .expect("prepare offline export delivery with real plugin");
    if delivery.requires_state_entry() {
        delivery
            .enter_state(AudioContinuityEpoch::new(1), 0)
            .expect("enter export continuity");
    }
    let mut output = [0.0_f32; 128];
    delivery
        .render_into_cancellable(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 64,
            },
            &mut output,
            &ExecutionCancellationToken::new(),
        )
        .expect("execute installed plugin through export queue delivery");
    for (frame, pair) in output.chunks_exact(2).enumerate() {
        assert!(
            (pair[0] - 0.125).abs() <= 1e-6,
            "left frame {frame}: {}",
            pair[0]
        );
        assert!(
            (pair[1] + 0.125).abs() <= 1e-6,
            "right frame {frame}: {}",
            pair[1]
        );
    }
}

#[test]
fn timeline_audio_sample_range_matches_frame_duration() {
    let range = TimelineRenderRange {
        source_start: TimelineTime::ZERO,
        total_frames: 50,
        fps_num: 25,
        fps_den: 1,
        sequence_frame_rate: Rational::FPS_25,
        frame_sampling: crate::preset::ExportFrameSampling::FrameHold,
    };
    assert_eq!(timeline_audio_sample_range(range, 48_000), Ok((0, 96_000)));
}

#[test]
fn ffmpeg_audio_output_lowering_rejects_unnegotiated_layouts() {
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::Mono),
        Some("mono")
    );
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::Stereo),
        Some("stereo")
    );
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::Surround51Side),
        Some("5.1(side)")
    );
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::Surround51Back),
        Some("5.1")
    );
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::Surround71),
        Some("7.1")
    );
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::discrete(8).expect("discrete layout")),
        None
    );
}

#[test]
fn ffmpeg_codec_args_lower_profiles_and_vbv_without_ambiguous_bitrate_mode() {
    let mut h264 = Command::new("ffmpeg");
    apply_video_codec_args(
        &mut h264,
        &VideoCodecConfig::H264 {
            profile: crate::preset::H264Profile::High,
            rate_control: VideoRateControl::constrained_quality(18, 8_000, 16_000),
        },
        crate::video_encoding::ResolvedVideoCodingStructure::H26xLongGop {
            keyframe_interval_frames: 60,
            max_b_frames: 3,
            closed_gop: true,
            scene_cut: crate::video_encoding::VideoSceneCutPolicy::Disabled,
        },
        crate::hardware_encoding::ResolvedVideoEncoder::Libx264,
    );
    let h264_args = h264
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(h264_args.windows(2).any(|pair| pair == ["-profile:v", "high"]));
    assert!(h264_args.windows(2).any(|pair| pair == ["-maxrate", "8000k"]));
    assert!(h264_args.windows(2).any(|pair| pair == ["-bufsize", "16000k"]));
    assert!(!h264_args.iter().any(|arg| arg == "-b:v"));
    assert!(h264_args.windows(2).any(|pair| pair == ["-g", "60"]));
    assert!(h264_args.windows(2).any(|pair| pair == ["-bf", "3"]));
    assert!(h264_args.windows(2).any(|pair| pair == ["-flags", "+cgop"]));

    let mut hevc = Command::new("ffmpeg");
    apply_video_codec_args(
        &mut hevc,
        &VideoCodecConfig::Hevc {
            profile: HevcProfile::Main10,
            rate_control: VideoRateControl::constant_quality(20),
        },
        crate::video_encoding::ResolvedVideoCodingStructure::H26xLongGop {
            keyframe_interval_frames: 50,
            max_b_frames: 2,
            closed_gop: true,
            scene_cut: crate::video_encoding::VideoSceneCutPolicy::Adaptive,
        },
        crate::hardware_encoding::ResolvedVideoEncoder::Libx265,
    );
    let hevc_args = hevc
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(hevc_args.windows(2).any(|pair| pair == ["-c:v", "libx265"]));
    assert!(hevc_args.windows(2).any(|pair| pair == ["-profile:v", "main10"]));
    assert!(hevc_args.windows(2).any(|pair| pair == ["-crf", "20"]));
    assert!(hevc_args.windows(2).any(|pair| pair == ["-g", "50"]));
    assert!(hevc_args.windows(2).any(|pair| pair == ["-bf", "2"]));
}

#[test]
fn export_video_signal_args_bind_bit_depth_range_and_matrix_conversion() {
    let mut settings = mondrian_timeline::sequence::SequenceSettings::default();
    settings.color.program_output.color_space = ColorSpace::Rec2100Pq;
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p10le",
    );
    delivery.color_target.color_space = ColorSpace::Rec2100Pq;

    let mut cmd = Command::new("ffmpeg");
    apply_export_video_signal_args(&mut cmd, &settings, &delivery);
    let args = cmd.get_args().map(|arg| arg.to_string_lossy().to_string()).collect::<Vec<_>>();

    assert!(args.windows(2).any(|pair| pair == ["-pix_fmt", "yuv420p10le"]));
    assert!(args.windows(2).any(|pair| pair == ["-color_range", "tv"]));
    assert!(args.windows(2).any(|pair| {
            pair[0] == "-vf"
                && pair[1]
                    == "scale=iw:ih:in_range=full:out_range=limited:out_color_matrix=bt2020,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc,setsar=1/1"
        }));
    assert!(args.windows(2).any(|pair| pair == ["-field_order", "progressive"]));
}

#[test]
fn prores_xq_keeps_legal_twelve_bit_delivery_separate_from_encoder_input() {
    let settings = SequenceSettings::default();
    let delivery = crate::delivery::resolve_export_delivery(
        &crate::preset::ExportPreset::prores_4444_alpha(),
        &settings,
        &mondrian_core::ProjectColorEnvironment::default(),
    )
    .expect("valid ProRes 4444 XQ delivery");
    assert_eq!(delivery.bit_depth, DeliveryBitDepth::Twelve);
    assert_eq!(delivery.video_range, VideoRange::Legal);
    assert_eq!(delivery.pixel_format, "yuva444p12le");
    let mut command = Command::new("ffmpeg");
    apply_export_video_signal_args(&mut command, &settings, &delivery);
    let args = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(args.windows(2).any(|pair| pair == ["-color_range", "tv"]));
    #[cfg(target_os = "macos")]
    assert!(args.windows(2).any(|pair| pair == ["-pix_fmt", "ayuv64le"]));
}

#[test]
fn interlaced_signal_args_and_validation_share_tff_contract() {
    let settings = SequenceSettings {
        frame_rate: Rational::FPS_25,
        field_order: mondrian_core::timeline_data::FieldOrder::UpperFirst,
        ..SequenceSettings::default()
    };
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Legal,
        ExportChromaSampling::Yuv422,
        "yuv422p10le",
    );
    delivery.field_order = mondrian_core::timeline_data::FieldOrder::UpperFirst;
    delivery.artifact = ResolvedExportArtifactEncoding::MediaFile {
        container: Container::Mov,
        video: VideoCodecConfig::ProRes { profile: crate::preset::ProResProfile::Hq },
        audio: AudioCodecConfig::Pcm { bit_depth: 24 },
    };

    let mut cmd = Command::new("ffmpeg");
    apply_export_video_signal_args(&mut cmd, &settings, &delivery);
    let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert!(args.windows(2).any(|pair| pair == ["-field_order", "tt"]));
    assert!(args.windows(2).any(|pair| pair == ["-top", "1"]));
    assert!(args.windows(2).any(|pair| pair == ["-flags", "+ildct+ilme"]));
    assert!(args
        .windows(2)
        .any(|pair| { pair[0] == "-vf" && pair[1].contains("out_color_matrix=bt709:interl=1") }));

    let expected = expected_export_video_signal(&settings, &delivery)
        .expect("qualified TFF signal expectation");
    assert_eq!(expected.field_order.as_deref(), Some("tt"));
}

#[test]
fn color_tag_args_use_export_output_color_space() {
    let mut settings = SequenceSettings::default();
    settings.color.program_output.color_space = ColorSpace::Rec2100Pq;
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p10le",
    );
    delivery.color_target.color_space = ColorSpace::Rec2100Pq;
    let mut cmd = Command::new("ffmpeg");
    apply_export_video_signal_args(&mut cmd, &settings, &delivery);
    let args = cmd.get_args().map(|arg| arg.to_string_lossy().to_string()).collect::<Vec<_>>();

    assert!(args.windows(2).any(|pair| pair == ["-color_primaries", "bt2020"]));
    assert!(args.windows(2).any(|pair| pair == ["-color_trc", "smpte2084"]));
    assert!(args.windows(2).any(|pair| pair == ["-colorspace", "bt2020nc"]));
}

#[test]
fn encoder_signal_params_write_vui_tags_and_merge_hdr_metadata() {
    let mut settings = SequenceSettings::default();
    settings.color.program_output.color_space = ColorSpace::Rec2100Pq;
    settings.delivery.hdr_mastering_display =
        Some(mondrian_core::VideoMasteringDisplayMetadata::rec2100_1000_nit_reference());
    settings.delivery.hdr_content_light =
        Some(mondrian_core::VideoContentLightMetadata::rec2100_1000_nit_reference());
    settings.delivery.static_hdr_metadata_policy = StaticHdrMetadataPolicy::WriteAuthored;
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p10le",
    );
    delivery.color_target.color_space = ColorSpace::Rec2100Pq;

    let mut cmd = Command::new("ffmpeg");
    apply_encoder_signal_params(
        &mut cmd,
        &crate::preset::VideoCodecConfig::Hevc {
            profile: crate::preset::HevcProfile::Main10,
            rate_control: VideoRateControl::constant_quality(20),
        },
        crate::hardware_encoding::ResolvedVideoEncoder::Libx265,
        &settings,
        &delivery,
    )
    .expect("valid encoder signal params");
    let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert_eq!(args.len(), 2);
    assert_eq!(args[0], "-x265-params");
    assert!(
        args[1].contains("colorprim=bt2020"),
        "VUI primaries must reach the bitstream"
    );
    assert!(args[1].contains("transfer=smpte2084"));
    assert!(args[1].contains("colormatrix=bt2020nc"));
    assert!(args[1].contains("keyint=50:min-keyint=50:bframes=3"));
    assert!(args[1].contains("scenecut=0:open-gop=0"));
    assert!(args[1].contains("master-display="));
    assert!(args[1].contains(":max-cll="));

    let mut cmd = Command::new("ffmpeg");
    apply_encoder_signal_params(
        &mut cmd,
        &crate::preset::VideoCodecConfig::H264 {
            profile: crate::preset::H264Profile::High,
            rate_control: VideoRateControl::constant_quality(20),
        },
        crate::hardware_encoding::ResolvedVideoEncoder::Libx264,
        &settings,
        &delivery,
    )
    .expect("valid encoder signal params");
    let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert_eq!(args.len(), 2);
    assert_eq!(args[0], "-x264-params");
    assert!(args[1].contains("keyint=50:min-keyint=50:bframes=3"));
    assert!(args[1].contains("scenecut=0:open-gop=0"));
    assert!(args[1].contains("colorprim=bt2020"));
    assert!(args[1].contains("transfer=smpte2084"));
    assert!(args[1].contains("colormatrix=bt2020nc"));
}

#[test]
fn color_tag_args_skip_camera_log_spaces_without_standard_delivery_tags() {
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Full,
        ExportChromaSampling::Yuv422,
        "yuv422p10le",
    );
    for color_space in [
        ColorSpace::AppleLogBt2020,
        ColorSpace::SonySLog3SGamut3,
        ColorSpace::SonySLog3SGamut3Cine,
        ColorSpace::ArriLogC3WideGamut3,
        ColorSpace::ArriLogC4WideGamut4,
        ColorSpace::CanonLog2CinemaGamutD55,
        ColorSpace::CanonLog3CinemaGamutD55,
        ColorSpace::PanasonicVLogVGamut,
        ColorSpace::RedLog3G10WideGamutRgb,
        ColorSpace::BlackmagicFilmWideGamutGen5,
        ColorSpace::DjiDLogDGamut,
        ColorSpace::DavinciIntermediateWideGamut,
    ] {
        delivery.color_target.color_space = color_space;
        let mut settings = SequenceSettings::default();
        settings.color.program_output.color_space = color_space;
        let mut cmd = Command::new("ffmpeg");
        apply_export_video_signal_args(&mut cmd, &settings, &delivery);

        let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert!(!args.iter().any(|arg| {
            matches!(
                arg.as_str(),
                "-color_primaries" | "-color_trc" | "-colorspace"
            )
        }));
        assert!(args.iter().any(|arg| arg == "-vf"));
    }
}

#[test]
fn srgb_yuv_delivery_uses_bt709_matrix_without_relabeling_transfer() {
    let mut settings = SequenceSettings::default();
    settings.color.program_output.color_space = ColorSpace::Srgb;
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Eight,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p",
    );
    delivery.color_target.color_space = ColorSpace::Srgb;
    let mut cmd = Command::new("ffmpeg");

    apply_export_video_signal_args(&mut cmd, &settings, &delivery);

    let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert!(args.windows(2).any(|pair| pair == ["-color_trc", "iec61966-2-1"]));
    assert!(args.windows(2).any(|pair| pair == ["-colorspace", "bt709"]));
    assert!(args
        .windows(2)
        .any(|pair| { pair[0] == "-vf" && pair[1].contains("out_color_matrix=bt709") }));
}

#[test]
fn post_encode_expectations_come_from_the_same_signal_contract() {
    let mut settings = SequenceSettings::default();
    settings.color.program_output.color_space = ColorSpace::Rec2100Pq;
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p10le",
    );
    delivery.color_target.color_space = ColorSpace::Rec2100Pq;

    let expected =
        expected_export_video_signal(&settings, &delivery).expect("valid PQ signal contract");

    assert_eq!(expected.pixel_format.as_deref(), Some("yuv420p10le"));
    assert_eq!(expected.color_range.as_deref(), Some("tv"));
    assert_eq!(expected.color_primaries.as_deref(), Some("bt2020"));
    assert_eq!(expected.color_transfer.as_deref(), Some("smpte2084"));
    assert_eq!(expected.color_matrix.as_deref(), Some("bt2020nc"));
    assert_eq!(
        expected.sample_aspect_ratio,
        Some(mondrian_core::SampleAspectRatio::SQUARE)
    );
    assert_eq!(expected.field_order.as_deref(), Some("progressive"));
    assert!(!expected.require_color_tags_absent);
    assert_eq!(
        expected.static_hdr_metadata,
        crate::validator::ExpectedStaticHdrMetadata::Absent
    );

    settings.delivery.static_hdr_metadata_policy = StaticHdrMetadataPolicy::WriteAuthored;
    settings.delivery.hdr_mastering_display =
        Some(VideoMasteringDisplayMetadata::rec2100_1000_nit_reference());
    settings.delivery.hdr_content_light =
        Some(VideoContentLightMetadata::rec2100_1000_nit_reference());
    let expected = expected_export_video_signal(&settings, &delivery)
        .expect("valid static HDR metadata contract");
    let crate::validator::ExpectedStaticHdrMetadata::Exact(expected_static_hdr) =
        expected.static_hdr_metadata
    else {
        panic!("post-encode contract must retain authored static HDR metadata");
    };
    assert_eq!(
        expected_static_hdr.content_light,
        VideoContentLightMetadata::rec2100_1000_nit_reference()
    );
    settings.delivery.static_hdr_metadata_policy = StaticHdrMetadataPolicy::Omit;

    settings.color.program_output.color_space = ColorSpace::AppleLogBt2020;
    let mut prores = test_delivery_contract(
        DeliveryBitDepth::Twelve,
        VideoRange::Full,
        ExportChromaSampling::Yuv444,
        "yuv444p12le",
    );
    prores.color_target.color_space = ColorSpace::AppleLogBt2020;
    let expected =
        expected_export_video_signal(&settings, &prores).expect("valid ProRes signal contract");
    assert_eq!(expected.pixel_format.as_deref(), Some("yuv444p12le"));
    let prores_alpha = ResolvedExportDeliveryContract { pixel_format: "yuva444p12le", ..prores };
    let alpha_expected = expected_export_video_signal(&settings, &prores_alpha)
        .expect("valid ProRes alpha signal contract");
    assert_eq!(alpha_expected.pixel_format.as_deref(), Some("yuva444p12le"));
    assert!(expected.require_color_tags_absent);
}

#[test]
fn rec601_delivery_preserves_pal_and_ntsc_signal_tags() {
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Eight,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p",
    );
    for (color_space, primaries, transfer, matrix) in [
        (ColorSpace::Rec601Pal, "bt470bg", "bt470bg", "bt470bg"),
        (
            ColorSpace::Rec601Ntsc,
            "smpte170m",
            "smpte170m",
            "smpte170m",
        ),
    ] {
        delivery.color_target.color_space = color_space;
        let mut settings = SequenceSettings::default();
        settings.color.program_output.color_space = color_space;
        let expected = expected_export_video_signal(&settings, &delivery)
            .expect("valid Rec.601 signal contract");
        assert_eq!(expected.color_primaries.as_deref(), Some(primaries));
        assert_eq!(expected.color_transfer.as_deref(), Some(transfer));
        assert_eq!(expected.color_matrix.as_deref(), Some(matrix));

        let mut cmd = Command::new("ffmpeg");
        apply_export_video_signal_args(&mut cmd, &settings, &delivery);
        let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert!(args.windows(2).any(|pair| {
            pair[0] == "-vf" && pair[1].contains(&format!("out_color_matrix={matrix}"))
        }));
    }
}

#[test]
fn render_timeline_frame_into_clears_canvas_when_no_layers() {
    let mut seq = Sequence::new("empty");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Eight;
    let tb = seq.time_base();
    seq.in_point = Some(tt(0, tb));
    seq.out_point = Some(tt(10, tb));
    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut canvas = vec![77u8; 4 * 2 * 4];
    render_timeline_frame_into(
        &timeline,
        0,
        4,
        2,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        None,
        None,
        None,
        None,
    )
    .expect("render should pass");

    for px in canvas.chunks_exact(4) {
        assert_eq!(px, &[0, 0, 0, 255]);
    }

    let mut alpha_canvas = vec![77u8; 4 * 2 * 4];
    render_timeline_frame_into(
        &timeline,
        0,
        4,
        2,
        ExportAlphaMode::Preserve,
        &mut alpha_canvas,
        None,
        None,
        None,
        None,
    )
    .expect("alpha-preserving empty render should pass");
    assert!(alpha_canvas.chunks_exact(4).all(|pixel| pixel == [0, 0, 0, 0]));
}

#[test]
fn render_timeline_frame_into_preserves_or_flattens_alpha_explicitly() {
    let mut seq = Sequence::new("alpha-delivery");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Eight;
    let tb = seq.time_base();
    seq.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(255, 0, 0, 128),
                tt(0, tb),
                tt(1, tb),
            )
            .expect("alpha solid"),
        )
        .expect("add alpha solid");
    seq.in_point = Some(tt(0, tb));
    seq.out_point = Some(tt(1, tb));
    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut preserved = Vec::new();
    render_timeline_frame_into(
        &timeline,
        0,
        2,
        2,
        ExportAlphaMode::Preserve,
        &mut preserved,
        None,
        None,
        None,
        None,
    )
    .expect("preserve alpha render");
    assert!(preserved.chunks_exact(4).all(|pixel| pixel[3] == 128));

    let mut flattened = Vec::new();
    render_timeline_frame_into(
        &timeline,
        0,
        2,
        2,
        ExportAlphaMode::FlattenBlack,
        &mut flattened,
        None,
        None,
        None,
        None,
    )
    .expect("flatten alpha render");
    assert!(flattened.chunks_exact(4).all(|pixel| pixel[3] == 255));
}

#[test]
fn export_projects_authoring_transform_to_delivery_extents() {
    let projected = project_export_affine(
        [2.0, 0.0, 0.0, 0.0, 2.0, 0.0],
        Resolution { width: 1920, height: 1080 },
        Resolution { width: 1920, height: 1080 },
        Resolution { width: 3840, height: 2160 },
        Resolution { width: 1920, height: 1080 },
        "test media",
    )
    .expect("valid export projection");

    assert_eq!(projected, [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
}

#[test]
fn render_timeline_frame_into_uses_rgba64le_canvas_for_ten_bit_no_layers() {
    let mut seq = Sequence::new("empty-ten-bit");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    let tb = seq.time_base();
    seq.in_point = Some(tt(0, tb));
    seq.out_point = Some(tt(10, tb));
    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut canvas = vec![77u8; 4 * 2 * 4];
    render_timeline_frame_into(
        &timeline,
        0,
        4,
        2,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        None,
        None,
        None,
        None,
    )
    .expect("render should pass");

    assert_eq!(canvas.len(), 4 * 2 * 8);
    for px in canvas.chunks_exact(8) {
        assert_eq!(px, &[0, 0, 0, 0, 0, 0, 255, 255]);
    }
}

#[test]
fn export_color_stage_diagnostics_for_frame_tracks_output_boundary() {
    let mut seq = Sequence::new("export-stage-diagnostics");
    let tb = seq.time_base();
    seq.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(32, 96, 160, 255),
                tt(0, tb),
                tt(10, tb),
            )
            .expect("valid clip"),
        )
        .expect("add solid clip");
    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let _gpu_guard = GpuBoundaryFailureGuard::activate();
    let diagnostics = export_color_stage_diagnostics_for_frame(&timeline, 0, 2, 2)
        .expect("export stage diagnostics");

    assert_eq!(diagnostics.total_stages, 1);
    assert_eq!(diagnostics.cpu_input_stages, 0);
    assert_eq!(diagnostics.cpu_output_stages, 1);
    assert_eq!(diagnostics.gpu_color_stages, 0);
    assert_eq!(diagnostics.upload_stages, 0);
    assert_eq!(diagnostics.readback_stages, 0);
    assert_eq!(diagnostics.gpu_blockers, 0);
    assert_eq!(diagnostics.stage_pixels, 4);
}

#[test]
fn render_timeline_frame_respects_reject_missing_media_color_metadata() {
    let mut seq = Sequence::new("missing-media-color");
    seq.settings.color.input.missing_metadata_policy = MissingColorMetadataPolicy::RejectMedia;
    let tb = seq.time_base();
    let asset_id = AssetId::new();
    seq.video_tracks[0]
        .add_clip(Clip::new(asset_id, tt(0, tb), tt(1, tb)).expect("valid clip"))
        .expect("add clip");

    let temp_path = std::env::temp_dir().join(format!(
        "mondrian-missing-color-{}.mov",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ));
    std::fs::write(&temp_path, []).expect("create placeholder media path");

    let color_diagnostic = mondrian_media::VideoColorDiagnostic {
        color_range: mondrian_media::DecodedVideoRange::Unknown,
        sampling: None,
        interpretation: mondrian_media::DetectedColorInterpretation {
            candidate_color_space: None,
            confidence: mondrian_media::VideoColorInterpretationConfidence::None,
            source: mondrian_media::VideoColorSpaceSource::MissingMetadata,
            method: mondrian_media::VideoColorDetectionMethod::MissingMetadata,
            evidence: Vec::new(),
            warnings: vec![mondrian_media::VideoColorInterpretationWarning::MissingCicpTags],
            user_overridable: true,
        },
        metadata: Some(mondrian_media::VideoColorMetadata {
            primaries: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
            transfer: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
            matrix: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
        }),
        metadata_hints: Vec::new(),
        hdr_metadata: Vec::new(),
    };
    let mut media = HashMap::new();
    media.insert(
        asset_id,
        test_media_dependency(
            temp_path.clone(),
            None,
            AssetMediaInterpretation::default(),
            Some(color_diagnostic),
        ),
    );
    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media,
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut canvas = Vec::new();
    let mut counts = InputColorResolutionSourceCounts::default();
    let err = render_timeline_frame_into(
        &timeline,
        0,
        1,
        1,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        Some(&mut counts),
        None,
        None,
        None,
    )
    .expect_err("missing color metadata should be rejected before decode");

    assert!(err.contains("missing color metadata"));
    assert!(err.contains(temp_path.to_string_lossy().as_ref()));
    assert!(err.contains("source=MissingMetadata"));
    assert!(err.contains("primaries=unspecified"));
    assert_eq!(
        counts.count(InputColorResolutionSource::MissingPolicyRejectMedia),
        1
    );
    let _ = std::fs::remove_file(temp_path);
}

#[test]
fn filename_log_suggestion_cannot_change_export_pixels_but_override_does() {
    let root = std::env::temp_dir().join(format!(
        "mondrian-export-filename-color-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("create filename-color root");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/small/h264-bframes.mp4");
    let plain_path = root.join("camera-original.mp4");
    let suggested_path = root.join("camera-S-Log3_S-Gamut3.Cine.mp4");
    std::fs::copy(&fixture, &plain_path).expect("copy plain synthetic source");
    std::fs::copy(&fixture, &suggested_path).expect("copy renamed synthetic source");
    assert_eq!(
        std::fs::read(&plain_path).expect("read plain source"),
        std::fs::read(&suggested_path).expect("read renamed source"),
        "the regression must vary only the file name"
    );

    let missing_metadata = mondrian_media::VideoColorMetadata {
        primaries: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
        transfer: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
        matrix: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
    };
    let suggestion = mondrian_media::parse_video_color_metadata_hint(
        mondrian_media::VideoColorMetadataHintScope::FileName,
        "filename",
        suggested_path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("UTF-8 test name"),
    )
    .expect("complete camera pair remains visible as a suggestion");
    let plain_interpretation =
        mondrian_media::interpret_video_color_metadata(&missing_metadata, None, &[]);
    let suggested_interpretation = mondrian_media::interpret_video_color_metadata(
        &missing_metadata,
        None,
        std::slice::from_ref(&suggestion),
    );
    assert_eq!(
        suggested_interpretation.candidate_color_space,
        Some(ColorSpace::SonySLog3SGamut3Cine)
    );
    assert_eq!(
        suggested_interpretation.executable_color_space_from_probe(
            Some(mondrian_media::ProvenVideoSampling {
                pixel_format: mondrian_core::PixelFormat::Yuv420p,
                bit_depth: 8,
                has_alpha: false,
            }),
            Some(&missing_metadata),
            std::slice::from_ref(&suggestion),
        ),
        None
    );

    let diagnostic = |interpretation: mondrian_media::DetectedColorInterpretation,
                      hints: Vec<mondrian_media::VideoColorMetadataHint>| {
        mondrian_media::VideoColorDiagnostic {
            color_range: mondrian_media::DecodedVideoRange::Limited,
            sampling: None,
            interpretation,
            metadata: Some(missing_metadata.clone()),
            metadata_hints: hints,
            hdr_metadata: Vec::new(),
        }
    };
    let snapshot = |path: PathBuf,
                    color_diagnostic: mondrian_media::VideoColorDiagnostic,
                    override_color_space: Option<ColorSpace>| {
        let mut sequence = Sequence::new("filename color authority");
        let time_base = sequence.time_base();
        let asset_id = AssetId::new();
        let mut clip =
            Clip::new(asset_id, tt(0, time_base), tt(10, time_base)).expect("valid media clip");
        clip.media_interpretation_mut()
            .expect("media interpretation")
            .color_space_override = override_color_space;
        sequence.video_tracks[0].add_clip(clip).expect("add media clip");
        sequence.in_point = Some(tt(0, time_base));
        sequence.out_point = Some(tt(10, time_base));
        let mut dependency = test_media_dependency(
            path,
            None,
            AssetMediaInterpretation::default(),
            Some(color_diagnostic),
        );
        dependency.source_resolution = Some(Resolution { width: 64, height: 64 });
        TimelineExportSnapshot {
            sequence,
            sequences: Vec::new(),
            media: HashMap::from([(asset_id, dependency)]),
            color_environment: mondrian_core::ProjectColorEnvironment::default(),
            prepared_execution: None,
            range: TimelineExportRange::SequenceInOut,
        }
    };

    let plain = snapshot(
        plain_path,
        diagnostic(plain_interpretation, Vec::new()),
        None,
    );
    let suggested = snapshot(
        suggested_path.clone(),
        diagnostic(suggested_interpretation.clone(), vec![suggestion.clone()]),
        None,
    );
    let overridden = snapshot(
        suggested_path,
        diagnostic(suggested_interpretation, vec![suggestion]),
        Some(ColorSpace::SonySLog3SGamut3Cine),
    );
    let render = |timeline: &TimelineExportSnapshot| {
        let mut canvas = Vec::new();
        let mut counts = InputColorResolutionSourceCounts::default();
        render_timeline_frame_into(
            timeline,
            0,
            16,
            16,
            ExportAlphaMode::FlattenBlack,
            &mut canvas,
            Some(&mut counts),
            None,
            None,
            None,
        )
        .expect("render synthetic source");
        (canvas, counts)
    };

    let (plain_pixels, plain_counts) = render(&plain);
    let (suggested_pixels, suggested_counts) = render(&suggested);
    let (override_pixels, override_counts) = render(&overridden);
    assert_eq!(plain_pixels, suggested_pixels);
    assert_eq!(plain_counts, suggested_counts);
    assert_eq!(
        plain_counts.count(InputColorResolutionSource::MissingPolicyAssumeRec709),
        1
    );
    assert_ne!(override_pixels, plain_pixels);
    assert_eq!(
        override_counts.count(InputColorResolutionSource::Override),
        1
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn shared_compositor_applies_media_effects_for_export() {
    let mut scratch = mondrian_renderer::TimelineCompositeScratch::default();
    let media = test_working_frame(&[120, 80, 40, 255], 1, 1);
    let output = mondrian_renderer::composite_timeline_elements(
        1,
        1,
        &[mondrian_renderer::TimelineCompositeElement::Media(
            mondrian_renderer::TimelineMediaLayer {
                frame: &media,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                effect_graph: compile_reference_effect_graph(&EffectRenderPlan {
                    ops: vec![mondrian_effects::EffectRenderOp::ColorAdjust {
                        exposure: 0.0,
                        contrast: 1.0,
                        saturation: 0.0,
                        working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                    }],
                })
                .expect("compile media effect graph"),
                frame_seed: 0,

                processor_input_plan: None,
            },
        )],
        mondrian_renderer::TimelineCompositeOptions::default(),
        &mut scratch,
    )
    .expect("composite export media effect");

    assert_eq!(output[0], output[1]);
    assert_eq!(output[1], output[2]);
    assert_eq!(output[3], 255);
}

#[test]
fn shared_compositor_respects_adjustment_order_for_export() {
    let mut scratch = mondrian_renderer::TimelineCompositeScratch::default();
    let lower = test_working_frame(&[255, 0, 0, 255, 255, 0, 0, 255], 2, 1);
    let upper = test_working_frame(&[0, 0, 0, 0, 0, 255, 0, 255], 2, 1);
    let output = mondrian_renderer::composite_timeline_elements(
        2,
        1,
        &[
            mondrian_renderer::TimelineCompositeElement::Media(
                mondrian_renderer::TimelineMediaLayer {
                    frame: &lower,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                    effect_graph: compile_reference_effect_graph(&EffectRenderPlan::default())
                        .expect("compile identity graph"),
                    frame_seed: 0,

                    processor_input_plan: None,
                },
            ),
            mondrian_renderer::TimelineCompositeElement::Adjustment(
                mondrian_renderer::TimelineAdjustmentLayer {
                    processor_input_plan: None,
                    effect_graph: compile_reference_effect_graph(&EffectRenderPlan {
                        ops: vec![mondrian_effects::EffectRenderOp::ColorAdjust {
                            exposure: 0.0,
                            contrast: 1.0,
                            saturation: 0.0,
                            working_color_space: test_working_color_space(),
                        }],
                    })
                    .expect("compile adjustment graph"),
                    opacity: 1.0,
                    blend_policy: mondrian_effects::EffectPassBlendPolicy::Blend(BlendMode::Normal),
                    frame_seed: 0,
                },
            ),
            mondrian_renderer::TimelineCompositeElement::Media(
                mondrian_renderer::TimelineMediaLayer {
                    frame: &upper,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                    effect_graph: compile_reference_effect_graph(&EffectRenderPlan::default())
                        .expect("compile identity graph"),
                    frame_seed: 0,

                    processor_input_plan: None,
                },
            ),
        ],
        mondrian_renderer::TimelineCompositeOptions::default(),
        &mut scratch,
    )
    .expect("composite export adjustment stack");

    assert_eq!(output[0], output[1]);
    assert_eq!(output[1], output[2]);
    assert!(output[0] > 0);
    assert_eq!(output[3], 255);
    assert!(output[5] > output[4]);
    assert!(output[5] > output[6]);
    assert_eq!(output[7], 255);
}

#[test]
fn ten_bit_cpu_float_fallback_does_not_record_precision_failure() {
    let mut seq = Sequence::new("high-bit-float-fallback");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    let tb = seq.time_base();
    seq.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(128, 128, 128, 255),
                tt(0, tb),
                tt(1, tb),
            )
            .expect("valid clip"),
        )
        .expect("add solid clip");
    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut export_diagnostics = ExportJobColorDiagnostics::default();
    let mut canvas = vec![0u8; 2 * 2 * 8];
    render_timeline_frame_into(
        &timeline,
        0,
        2,
        2,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        None,
        None,
        None,
        Some(&mut export_diagnostics),
    )
    .expect("render high-bit should pass");

    assert_eq!(canvas.len(), 2 * 2 * 8);
    assert_eq!(
        export_diagnostics.output_precision_failures, 0,
        "high-bit float path should not record precision failure"
    );
    assert_eq!(
        export_diagnostics.output_precision_failure_reasons.total(),
        0,
        "high-bit float path should have zero precision failure reasons"
    );
}

#[test]
fn ten_bit_cpu_fallback_produces_correct_rgba64le_canvas() {
    let mut seq = Sequence::new("high-bit-canvas-check");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    let tb = seq.time_base();
    seq.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(200, 100, 50, 255),
                tt(0, tb),
                tt(1, tb),
            )
            .expect("valid clip"),
        )
        .expect("add solid clip");
    let timeline = TimelineExportSnapshot {
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut canvas = vec![0u8; 2 * 2 * 8];
    render_timeline_frame_into(
        &timeline,
        0,
        2,
        2,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        None,
        None,
        None,
        None,
    )
    .expect("render high-bit canvas");

    assert_eq!(canvas.len(), 2 * 2 * 8);
    for px in canvas.chunks_exact(8) {
        let r = u16::from_le_bytes([px[0], px[1]]);
        let g = u16::from_le_bytes([px[2], px[3]]);
        let b = u16::from_le_bytes([px[4], px[5]]);
        let a = u16::from_le_bytes([px[6], px[7]]);
        assert!(r > 0, "R channel should be nonzero in rgba64le");
        assert!(g > 0, "G channel should be nonzero in rgba64le");
        assert!(b > 0, "B channel should be nonzero in rgba64le");
        assert_eq!(a, u16::MAX, "alpha should be 1.0 in rgba64le");
    }
}

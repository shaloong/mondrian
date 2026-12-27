//! A/B comparison of the two established delivery paths with the same real plugin.
use super::{
    publish_gain_preview, wait_for_gain_gpu_candidate, wait_for_gain_gpu_completion, AppState,
    DeviceGainPicture, Duration, Instant, Resolution, DEVICE_GAIN_SMOKE, FRAMES,
};
use crate::app::headless_preview_presentation::{
    apply_headless_gpu_resource_facts, HeadlessPreviewRuntime,
};
use crate::app::headless_viewer_gpu::{HeadlessGpuCompletionDeadline, HeadlessViewerGpuAdapter};
use crate::app::playback::FramePresentationPreflight;
use crate::app::preview_runtime::PreviewVisualGpuCompletionDisposition;

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires an optimized Product and real Blackmagic Gain on Metal"]
fn blackmagic_metal_mixed_preview_compares_native_and_file_transfers() {
    super::qualify_blackmagic_metal(DeviceGainPicture {
        project: Resolution::FHD,
        preview: Some(Resolution::FHD),
        export: false,
        comparison: Some(super::GainTransferComparison::Preview),
        ..DEVICE_GAIN_SMOKE
    });
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[test]
#[ignore = "requires an optimized Product and GPUGain with Vulkan/OpenCL sharing"]
fn support_gpu_gain_vulkan_mixed_preview_compares_native_and_file_transfers() {
    super::qualify_support_gpu_gain(DeviceGainPicture {
        project: Resolution::FHD,
        preview: Some(Resolution::FHD),
        export: false,
        comparison: Some(super::GainTransferComparison::Preview),
        ..DEVICE_GAIN_SMOKE
    });
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires optimized Product, official GPUGain and physical DX12/OpenCL sharing"]
fn support_gpu_gain_dx12_mixed_preview_compares_transfers_and_retires_seek_bursts() {
    assert_eq!(std::env::var("WGPU_BACKEND").as_deref(), Ok("dx12"));
    super::qualify_support_gpu_gain(DeviceGainPicture {
        project: Resolution::FHD,
        preview: Some(Resolution::FHD),
        export: false,
        comparison: Some(super::GainTransferComparison::Dx12Preview),
        ..DEVICE_GAIN_SMOKE
    });
}

const DX12_SEEK_GROUPS: usize = 24;

pub(super) fn compare_transfers(state: &mut AppState, seek_bursts: bool) {
    const MEASURED_PER_PHASE: usize = 20;
    let groups = seek_bursts.then(|| match std::env::var("MONDRIAN_OPENFX_DX12_SEEK_GROUPS") {
        Ok(value) => {
            let groups = value.parse().expect("DX12 seek group count must be an integer");
            assert!((DX12_SEEK_GROUPS..=4096).contains(&groups));
            groups
        }
        Err(std::env::VarError::NotPresent) => DX12_SEEK_GROUPS,
        Err(error) => panic!("invalid DX12 seek group count: {error}"),
    });
    let baseline = groups
        .filter(|&groups| groups > DX12_SEEK_GROUPS)
        .map(|groups| (groups, observe_process_tree("before-viewer", 0)));
    let preview = HeadlessPreviewRuntime::try_new_boxed().unwrap();
    let mut gpu = HeadlessViewerGpuAdapter::new().unwrap();
    apply_headless_gpu_resource_facts(&preview, state, &mut gpu).unwrap();
    let device = gpu.effect_frontier_device().expect("physical native output device");
    let project_extent = state.active_sequence().unwrap().settings.resolution;
    let mut measured_extent = None;
    let mut samples = [Vec::new(), Vec::new()];

    // Each route gets the same warmup and frame order. Reverse their order
    // in the second pair so warming the device cannot favor one route.
    for native in [false, true, true, false] {
        preview.set_effect_frontier_device(native.then_some(device.clone()));
        preview.invalidate_viewer_frames();
        for (index, number) in
            FRAMES.into_iter().cycle().enumerate().take(FRAMES.len() + MEASURED_PER_PHASE)
        {
            state.seek(number).unwrap();
            let started = Instant::now();
            let deadline = started + Duration::from_secs(10);
            let frame = wait_for_gain_gpu_candidate(&preview, state, deadline);
            let prefix_us = started.elapsed().as_micros() as u64;
            assert_eq!(frame.frame, number);
            assert!(matches!(
                state.preflight_frame_presentation(frame.presentation_ticket(), Instant::now()),
                FramePresentationPreflight::MaySubmit
            ));
            let submitted =
                gpu.submit(*frame, HeadlessGpuCompletionDeadline::at(deadline)).unwrap();
            assert!(submitted.heterogeneous);
            let mut completed = wait_for_gain_gpu_completion(&mut gpu, deadline);
            let batch = completed.heterogeneous_completion.as_ref().expect("mixed Gain completion");
            assert!(batch.failure().is_none(), "{:?}", batch.failure());
            let [continuation] = batch.continuations() else {
                panic!("expected one mixed Gain continuation");
            };
            let evidence = continuation.evidence();
            let extent = evidence.recorded().frame_extent();
            assert_eq!(
                *measured_extent.get_or_insert(extent),
                extent,
                "both transfer modes must process the same physical source extent"
            );
            let raster_bytes = u64::from(extent.width()) * u64::from(extent.height()) * 16;
            assert_eq!(evidence.completed_uploads().len(), 1);
            assert_eq!(
                evidence.recorded().upload_bytes(),
                if native { 0 } else { raster_bytes }
            );
            assert_eq!(evidence.readback_bytes(), None);

            let terminal = completed.frame.take_heterogeneous_gpu_execution().unwrap();
            assert!(matches!(
                preview.finalize_heterogeneous_gpu_completion(terminal, batch, false).unwrap(),
                PreviewVisualGpuCompletionDisposition::PublishCurrent
            ));
            publish_gain_preview(&preview, state, &mut gpu, &mut completed);
            if index >= FRAMES.len() {
                samples[usize::from(native)]
                    .push((prefix_us, started.elapsed().as_micros() as u64));
            }
        }
    }

    let extent = measured_extent.expect("the benchmark must render at least one frame");
    let (width, height) = (extent.width(), extent.height());
    let raster_bytes = u64::from(width) * u64::from(height) * 16;
    for (mode, times) in ["file", "native"].into_iter().zip(samples) {
        let percentiles = |mut values: Vec<u64>| {
            values.sort_unstable();
            let rank = |p: usize| (values.len() * p).div_ceil(100) - 1;
            (values[rank(50)], values[rank(95)])
        };
        let (prefix_p50, prefix_p95) = percentiles(times.iter().map(|x| x.0).collect());
        let (total_p50, total_p95) = percentiles(times.iter().map(|x| x.1).collect());
        println!(
            "Mixed Gain Preview {mode} {width}x{height} of {project_extent} samples={} prefix_us_p50={prefix_p50} prefix_us_p95={prefix_p95} total_us_p50={total_p50} total_us_p95={total_p95} upload_bytes_per_frame={}",
            times.len(), if mode == "native" { 0 } else { raster_bytes },
        );
    }
    if let Some(groups) = groups {
        preview.set_effect_frontier_device(Some(device));
        verify_seek_retirement(state, &preview, &mut gpu, groups);
    }

    let deadline = Instant::now() + Duration::from_secs(15);
    assert!(gpu.release_preview_decoder_dependencies_until(deadline).is_complete());
    assert!(preview.shutdown_until(deadline).all_workers_terminated());
    assert!(gpu.shutdown_until(deadline).qualifies_normal_runtime());
    if let Some((groups, baseline)) = baseline {
        assert_eq!(observe_process_tree("after-shutdown", groups), baseline);
    }
}

fn observe_process_tree(phase: &str, groups: usize) -> u32 {
    use mondrian_platform::{ProcessMemoryProbe, ProcessMemoryScope, SystemPlatformService};

    let sample = SystemPlatformService.product_process_tree_memory();
    assert!(
        sample.is_complete_for(ProcessMemoryScope::ProductProcessTree),
        "{sample:?}"
    );
    println!(
        "Mixed Gain DX12 {phase} groups={groups} processes={} private_bytes={} resident_bytes={}",
        sample.observed_process_count,
        sample.private_memory_bytes.unwrap(),
        sample.resident_bytes.unwrap(),
    );
    sample.observed_process_count
}

/// Repeatedly replace an already submitted frame with the latest seek. Time
/// the recovery independently of the settled-frame transfer comparison.
fn verify_seek_retirement(
    state: &mut AppState,
    preview: &HeadlessPreviewRuntime,
    gpu: &mut HeadlessViewerGpuAdapter,
    groups: usize,
) {
    let [first, intermediate, latest, _] = FRAMES;
    let mut recovery_times = Vec::with_capacity(groups);
    let mut highest_recorded_device_bytes = 0;
    let sample_cadence = (groups > DX12_SEEK_GROUPS).then(|| groups.div_ceil(12));

    if sample_cadence.is_some() {
        observe_process_tree("warm-viewer", 0);
    }
    for group in 1..=groups {
        let deadline = Instant::now() + Duration::from_secs(10);
        state.seek(first).unwrap();
        let frame = wait_for_gain_gpu_candidate(preview, state, deadline);
        assert_eq!(frame.frame, first);
        let obsolete = gpu.submit(*frame, HeadlessGpuCompletionDeadline::at(deadline)).unwrap();
        assert!(obsolete.heterogeneous && gpu.has_submission_in_flight());

        let started = Instant::now();
        for target in [intermediate, first, latest] {
            state.seek(target).unwrap();
        }
        let candidate =
            preview.gpu_preview_frame(state.preview_frame_execution_request(Instant::now()));
        let fresh = match candidate {
            super::PreviewGpuFrameState::Ready(frame) => Some(frame),
            super::PreviewGpuFrameState::Loading => None,
            super::PreviewGpuFrameState::Unavailable(reason) => {
                panic!("latest seek unavailable: {reason:?}")
            }
            _ => panic!("latest seek did not reach Viewer scheduling"),
        };

        let mut completed = wait_for_gain_gpu_completion(gpu, deadline);
        assert_eq!(completed.submission_id, obsolete.submission_id);
        let batch = completed.heterogeneous_completion.as_ref().unwrap();
        assert!(batch.failure().is_none(), "{:?}", batch.failure());
        let terminal = completed.frame.take_heterogeneous_gpu_execution().unwrap();
        assert!(matches!(
            preview.finalize_heterogeneous_gpu_completion(terminal, batch, false).unwrap(),
            PreviewVisualGpuCompletionDisposition::Release
        ));
        assert!(!gpu.has_submission_in_flight());
        drop(completed);

        let frame = fresh.unwrap_or_else(|| wait_for_gain_gpu_candidate(preview, state, deadline));
        assert_eq!(frame.frame, latest);
        assert!(matches!(
            state.preflight_frame_presentation(frame.presentation_ticket(), Instant::now()),
            FramePresentationPreflight::MaySubmit
        ));
        let submitted = gpu.submit(*frame, HeadlessGpuCompletionDeadline::at(deadline)).unwrap();
        assert!(submitted.heterogeneous);
        let mut completed = wait_for_gain_gpu_completion(gpu, deadline);
        assert_eq!(completed.submission_id, submitted.submission_id);
        let batch = completed.heterogeneous_completion.as_ref().unwrap();
        assert!(batch.failure().is_none(), "{:?}", batch.failure());
        let [continuation] = batch.continuations() else {
            panic!("expected one current continuation");
        };
        let evidence = continuation.evidence();
        assert_eq!(evidence.recorded().upload_bytes(), 0);
        assert_eq!(evidence.readback_bytes(), None);
        highest_recorded_device_bytes =
            highest_recorded_device_bytes.max(evidence.recorded().recorded_device_bytes());
        let terminal = completed.frame.take_heterogeneous_gpu_execution().unwrap();
        assert!(matches!(
            preview.finalize_heterogeneous_gpu_completion(terminal, batch, false).unwrap(),
            PreviewVisualGpuCompletionDisposition::PublishCurrent
        ));
        publish_gain_preview(preview, state, gpu, &mut completed);
        assert!(!gpu.has_submission_in_flight());
        let (key, output) = preview.registered_gpu_output_artifact().expect("latest seek frame");
        assert!(gpu.has_current_physical_output_artifact(&key, &output));
        recovery_times.push(started.elapsed().as_micros());
        if sample_cadence.is_some_and(|cadence| group % cadence == 0 || group == groups) {
            let ownership = gpu.endurance_snapshot();
            assert_eq!(ownership.submission_owners(), 0);
            assert_eq!(ownership.physical_output_owners(), 1);
            assert_eq!(ownership.staged_successor_owners(), 0);
            assert_eq!(ownership.device_loss_count(), 0);
            assert_eq!(ownership.fatal_error_count(), 0);
            observe_process_tree("settled-seek", group);
        }
    }
    recovery_times.sort_unstable();
    let percentile = |p: usize| recovery_times[(recovery_times.len() * p).div_ceil(100) - 1];
    println!(
        "Mixed Gain DX12 seek bursts={groups} seeks_per_burst=3 recovery_us_p50={} recovery_us_p95={} highest_recorded_device_bytes={highest_recorded_device_bytes}",
        percentile(50), percentile(95)
    );
}

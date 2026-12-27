//! Measure real multi-frame export on each admitted OpenFX delivery path.
use super::{
    assert_gain_exr_pixels, gain_exr_preset, qualify_blackmagic_metal, AppState, DeviceGainPicture,
    Duration, GainTransferComparison, Instant, Resolution, DEVICE_GAIN_SMOKE, GAIN_GPU_EXPOSURE,
    SOURCE_FRAMES,
};
use crate::app::exporting::TimelineExportRequest;
use mondrian_export::preset::{ExportOutputPolicy, TimelineExportRange, TimelineExportSnapshot};
use mondrian_export::queue::{ExportPublicationState, JobStatus, RenderJob, RenderQueue};

#[test]
#[ignore = "requires an optimized Product and real Blackmagic Gain on Metal"]
fn blackmagic_metal_mixed_export_compares_native_and_file_transfers() {
    qualify_blackmagic_metal(DeviceGainPicture {
        project: Resolution::FHD,
        preview: None,
        export: false,
        comparison: Some(GainTransferComparison::Export),
        ..DEVICE_GAIN_SMOKE
    });
}

pub(super) fn compare_transfers(state: &AppState, source: &TimelineExportSnapshot, gain: f64) {
    const FRAME_COUNT: i64 = SOURCE_FRAMES as i64;
    let extent = state.active_sequence().unwrap().settings.resolution;
    let original = mondrian_export::queue::export_visual_frame_validation(source, 0, extent)
        .unwrap()
        .working_frame;
    let golden = original.rgba_f32();
    let expected_gain = gain * 2.0_f64.powf(f64::from(GAIN_GPU_EXPOSURE));
    let preset = gain_exr_preset(golden.color_space);
    let normal_policy = state.execution_resource_decision().export.resource_policy;
    let raster_bytes = u64::from(extent.width) * u64::from(extent.height) * 16;
    let mut file_policy = normal_policy;
    // The single-source graph needs the upload texture and GPU tail output.
    // This budget admits both with no surplus for a third IOSurface allocation.
    file_policy.effect_gpu_working_bytes = (2 * raster_bytes).try_into().unwrap();
    let queue = RenderQueue::new();
    let mut expected_readback = None;

    for native in [false, true, true, false] {
        let output_root = tempfile::tempdir().unwrap();
        let output = output_root.path().join("gain.exrseq");
        let config = state
            .build_timeline_export_config(TimelineExportRequest {
                preset: preset.clone(),
                sequence_id: None,
                range: TimelineExportRange::WorkArea {
                    start_frame: 0,
                    end_frame_exclusive: FRAME_COUNT,
                },
                output_path: output.clone(),
                output_policy: ExportOutputPolicy::CreateNew,
                broadcast_qc: None,
                regulatory_pse: None,
                frozen_ancillary: None,
            })
            .unwrap();
        queue.set_resource_policy(if native { normal_policy } else { file_policy });
        let start = Instant::now();
        let id = queue.enqueue(RenderJob::new(config)).unwrap();
        let job = loop {
            let job = queue.list_jobs().into_iter().find(|job| job.id == id).unwrap();
            if job.status.is_terminal() {
                break job;
            }
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "mixed Export did not finish: {job:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        let elapsed = start.elapsed();
        assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
        assert_eq!(job.publication, ExportPublicationState::Published);
        let visual = job.diagnostics.visual;
        assert_eq!(visual.heterogeneous_frames_completed, FRAME_COUNT as u64);
        assert_eq!(visual.heterogeneous_terminal_failures, 0);
        assert_eq!(
            visual.heterogeneous_upload_bytes,
            if native {
                0
            } else {
                raster_bytes * FRAME_COUNT as u64
            }
        );
        assert!(visual.heterogeneous_readback_bytes > 0);
        assert_eq!(
            visual.heterogeneous_readback_bytes,
            *expected_readback.get_or_insert(visual.heterogeneous_readback_bytes)
        );
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["output_pixel_format"], "gbrpf32le");
        let frames = manifest["frames"].as_array().unwrap();
        assert_eq!(frames.len(), FRAME_COUNT as usize);
        let mut files = std::collections::HashSet::new();
        for (index, frame) in frames.iter().enumerate() {
            assert_eq!(frame["index"], index);
            let name = frame["file_name"].as_str().unwrap();
            assert!(files.insert(name), "duplicate Gain output at frame {index}");
            let file = output.join(name);
            assert_gain_exr_pixels(&file, golden, expected_gain);
        }
        println!(
            "Mixed Gain Export {} {extent} frames={FRAME_COUNT} wall_ms={:.2} upload_bytes={} readback_bytes={}",
            if native { "native" } else { "file" },
            elapsed.as_secs_f64() * 1000.0,
            visual.heterogeneous_upload_bytes,
            visual.heterogeneous_readback_bytes,
        );
    }

    let shutdown = queue.shutdown_and_wait(Duration::from_secs(15));
    assert!(
        shutdown.worker_terminated && !shutdown.worker_panicked,
        "{shutdown:?}"
    );
}

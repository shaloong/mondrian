use std::ffi::OsStr;
use std::ops::Range;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;

use mondrian_core::ExecutionCancellationToken;
use mondrian_renderer::TimelineCpuVisualExecutionLease;

use crate::frame_contract::ExportFrameContract;
use crate::image_sequence::{
    frame_file_name, write_native_image_sequence_frame, ImageSequenceValidationContract,
};
use crate::preset::ImageSequenceFormat;

use super::{ExportFrameSink, JobExecutionResult};

struct FrameEncoder<'a> {
    contract: ImageSequenceValidationContract,
    pixels: ExportFrameContract,
    cancel: &'a ExecutionCancellationToken,
    cpu: TimelineCpuVisualExecutionLease,
}

impl FrameEncoder<'_> {
    fn encode(
        &self,
        directory: &Path,
        name: &str,
        pixels: &[u8],
    ) -> Result<(), JobExecutionResult> {
        if self.cancel.is_canceled() {
            return Err(JobExecutionResult::Cancelled);
        }
        let result = write_native_image_sequence_frame(
            &directory.join(name),
            self.contract,
            self.pixels,
            pixels,
            self.cancel,
            &self.cpu,
        );
        if self.cancel.is_canceled() {
            return Err(JobExecutionResult::Cancelled);
        }
        result.map_err(JobExecutionResult::Failed)
    }
}

struct Frame {
    name: String,
    pixels: Vec<u8>,
}

struct EncodedFrame {
    frame: Frame,
    result: Result<(), JobExecutionResult>,
}

struct EncodeAhead {
    request: SyncSender<Frame>,
    complete: Receiver<EncodedFrame>,
    // The second buffer is either here or owned by the encoder. A new frame
    // cannot enter the encoder until the previous frame is collected.
    spare: Option<Vec<u8>>,
    capacity_limit: usize,
}

/// A range writer may create staged children and report completed files. The
/// queue owner retains the directory's validation and publication authority.
pub(super) struct NativeImageDestination<'a> {
    pub directory: &'a Path,
    pub frame_indices: Range<u64>,
    pub on_written: &'a mut dyn FnMut(&OsStr),
}

pub(super) struct NativeImageSink<'a, 'output> {
    destination: NativeImageDestination<'output>,
    encoder: &'a FrameEncoder<'a>,
    ahead: Option<EncodeAhead>,
}

impl ExportFrameSink for NativeImageSink<'_, '_> {
    fn write(&mut self, index: u64, canvas: &mut Vec<u8>) -> Result<(), JobExecutionResult> {
        self.drain()?;
        if self.encoder.cancel.is_canceled() {
            return Err(JobExecutionResult::Cancelled);
        }
        if !self.destination.frame_indices.contains(&index) {
            return Err(JobExecutionResult::Failed(format!(
                "image frame {index} is outside the writer's assigned range {:?}",
                self.destination.frame_indices,
            )));
        }
        let name = frame_file_name(index, self.encoder.contract.format);
        if let Some(ahead) = &mut self.ahead
            && canvas.capacity() <= ahead.capacity_limit
        {
            let mut pixels = ahead.spare.take().expect("drained image buffer");
            std::mem::swap(&mut pixels, canvas);
            return ahead
                .request
                .send(Frame { name, pixels })
                .map_err(|_| JobExecutionResult::Failed("OpenEXR encoder stopped".to_owned()));
        }

        self.encoder.encode(self.destination.directory, &name, canvas)?;
        (self.destination.on_written)(OsStr::new(&name));
        Ok(())
    }

    fn drain(&mut self) -> Result<(), JobExecutionResult> {
        let Some(ahead) = &mut self.ahead else {
            return Ok(());
        };
        if ahead.spare.is_some() {
            return Ok(());
        }
        let EncodedFrame { frame, result } = ahead
            .complete
            .recv()
            .map_err(|_| JobExecutionResult::Failed("OpenEXR encoder stopped".to_owned()))?;
        ahead.spare = Some(frame.pixels);
        if self.encoder.cancel.is_canceled() {
            return Err(JobExecutionResult::Cancelled);
        }
        result?;
        (self.destination.on_written)(OsStr::new(&frame.name));
        Ok(())
    }
}

pub(super) fn with_native_image_sink(
    destination: NativeImageDestination<'_>,
    contract: ImageSequenceValidationContract,
    pixels: ExportFrameContract,
    cancel: &ExecutionCancellationToken,
    cpu: TimelineCpuVisualExecutionLease,
    encode_ahead_bytes: usize,
    run: impl FnOnce(&mut NativeImageSink<'_, '_>) -> JobExecutionResult,
) -> JobExecutionResult {
    if destination.frame_indices.is_empty() || destination.frame_indices.end > contract.frame_count
    {
        return JobExecutionResult::Failed("image writer has an invalid delivery range".into());
    }
    let encoder = FrameEncoder { contract, pixels, cancel, cpu };
    let Some(spare) = exr_spare_buffer(contract, pixels, encode_ahead_bytes) else {
        return run(&mut NativeImageSink { destination, encoder: &encoder, ahead: None });
    };

    thread::scope(|scope| {
        let path = destination.directory;
        let encoder = &encoder;
        let (request, requests) = mpsc::sync_channel::<Frame>(1);
        let (completed, complete) = mpsc::sync_channel(1);
        let Ok(worker) = thread::Builder::new().name("mondrian-exr-encode".into()).spawn_scoped(
            scope,
            move || {
                for frame in requests {
                    let result = encoder.encode(path, &frame.name, &frame.pixels);
                    if completed.send(EncodedFrame { frame, result }).is_err() {
                        break;
                    }
                }
            },
        ) else {
            return run(&mut NativeImageSink { destination, encoder, ahead: None });
        };
        let ahead = EncodeAhead {
            request,
            complete,
            spare: Some(spare),
            capacity_limit: encode_ahead_bytes,
        };
        let mut sink = NativeImageSink { destination, encoder, ahead: Some(ahead) };
        let mut outcome = run(&mut sink);
        if matches!(outcome, JobExecutionResult::ReversibleWorkCompleted)
            && let Err(failure) = sink.drain()
        {
            outcome = failure;
        }
        drop(sink);
        // The sink is dropped before joining. A failed/cancelled render closes
        // both channels and does not schedule the unwritten final frame.
        if worker.join().is_err() && matches!(outcome, JobExecutionResult::ReversibleWorkCompleted)
        {
            return JobExecutionResult::Failed("OpenEXR encoder panicked".to_owned());
        }
        outcome
    })
}

fn exr_spare_buffer(
    contract: ImageSequenceValidationContract,
    pixels: ExportFrameContract,
    limit: usize,
) -> Option<Vec<u8>> {
    if !matches!(
        contract.format,
        ImageSequenceFormat::OpenExrFloat | ImageSequenceFormat::OpenExrHalf
    ) {
        return None;
    }
    let bytes = (contract.width as usize)
        .checked_mul(contract.height as usize)?
        .checked_mul(pixels.bytes_per_pixel())?;
    if bytes == 0 || bytes > limit {
        return None;
    }
    let mut spare = Vec::new();
    spare.try_reserve_exact(bytes).ok()?;
    if spare.capacity() > limit {
        return None;
    }
    spare.resize(bytes, 0);
    Some(spare)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::ExportAlphaMode;
    use mondrian_core::{ColorSpace, Rational, SampleAspectRatio};
    use mondrian_renderer::TimelineCompositeScratch;
    use mondrian_storage::OwnedPublicationDirectory;

    fn exr_contract(format: ImageSequenceFormat) -> ImageSequenceValidationContract {
        ImageSequenceValidationContract {
            format,
            width: 16,
            height: 8,
            frame_count: 2,
            frame_rate: Rational::FPS_25,
            sample_aspect_ratio: SampleAspectRatio::SQUARE,
            color_space: ColorSpace::LinearRec709,
            alpha_mode: ExportAlphaMode::Preserve,
        }
    }

    #[test]
    fn exr_encode_ahead_reuses_one_canvas_and_preserves_ordered_bytes() {
        let parent = tempfile::tempdir().unwrap();
        let pixels = ExportFrameContract::FloatMasterRgba32;
        let cancel = ExecutionCancellationToken::new();
        let cpu = TimelineCompositeScratch::default().cpu_visual_execution_lease();
        for format in [
            ImageSequenceFormat::OpenExrFloat,
            ImageSequenceFormat::OpenExrHalf,
        ] {
            let contract = exr_contract(format);
            let bytes = pixels.canvas_len(contract.width, contract.height);
            let mut outputs = Vec::new();
            for grant in [bytes - 1, bytes] {
                let mut staging = OwnedPublicationDirectory::create_sibling(
                    &parent.path().join("output"),
                    "exr-ahead",
                )
                .unwrap();
                let directory = staging.path().to_owned();
                let outcome = with_native_image_sink(
                    NativeImageDestination {
                        directory: &directory,
                        frame_indices: 0..contract.frame_count,
                        on_written: &mut |name| staging.schedule_file_sync(name),
                    },
                    contract,
                    pixels,
                    &cancel,
                    cpu.clone(),
                    grant,
                    |sink| {
                        assert_eq!(sink.ahead.is_some(), grant == bytes);
                        let mut canvas = vec![0; bytes];
                        let first = canvas.as_ptr();
                        for index in 0..contract.frame_count {
                            for sample in canvas.chunks_exact_mut(4) {
                                sample.copy_from_slice(&(index as f32 * 0.5 + 0.25).to_le_bytes());
                            }
                            sink.write(index, &mut canvas).unwrap();
                            if let Some(ahead) = &sink.ahead {
                                assert!(ahead.spare.is_none());
                            }
                        }
                        assert_eq!(canvas.as_ptr(), first);
                        sink.drain().unwrap();
                        JobExecutionResult::ReversibleWorkCompleted
                    },
                );
                assert!(matches!(
                    outcome,
                    JobExecutionResult::ReversibleWorkCompleted
                ));
                outputs.push(
                    (0..contract.frame_count)
                        .map(|index| {
                            std::fs::read(staging.path().join(frame_file_name(index, format)))
                                .unwrap()
                        })
                        .collect::<Vec<_>>(),
                );
            }
            assert_ne!(outputs[0][0], outputs[0][1]);
            assert_eq!(outputs[0], outputs[1]);
        }
    }

    #[test]
    fn exr_encode_ahead_disjoint_ranges_share_one_ordered_publication() {
        let parent = tempfile::tempdir().unwrap();
        let target = parent.path().join("output");
        let mut staging = OwnedPublicationDirectory::create_sibling(&target, "exr-ranges").unwrap();
        let control = tempfile::tempdir().unwrap();
        let contract = ImageSequenceValidationContract {
            frame_count: 4,
            ..exr_contract(ImageSequenceFormat::OpenExrFloat)
        };
        let pixels = ExportFrameContract::FloatMasterRgba32;
        let bytes = pixels.canvas_len(contract.width, contract.height);
        let cancel = ExecutionCancellationToken::new();
        let cpu = TimelineCompositeScratch::default().cpu_visual_execution_lease();
        let encode = |directory: &Path, indices: Range<u64>, ahead| {
            let mut written = Vec::new();
            let outcome = with_native_image_sink(
                NativeImageDestination {
                    directory,
                    frame_indices: indices.clone(),
                    on_written: &mut |name| written.push(name.to_owned()),
                },
                contract,
                pixels,
                &cancel,
                cpu.clone(),
                ahead,
                |sink| {
                    let mut canvas = vec![0; bytes];
                    assert!(matches!(
                        sink.write(indices.end, &mut canvas),
                        Err(JobExecutionResult::Failed(reason)) if reason.contains("assigned range")
                    ));
                    for index in indices {
                        for sample in canvas.chunks_exact_mut(4) {
                            sample.copy_from_slice(&(index as f32 * 0.25).to_le_bytes());
                        }
                        sink.write(index, &mut canvas).unwrap();
                    }
                    // The scoped encoder must settle its final issued write.
                    JobExecutionResult::ReversibleWorkCompleted
                },
            );
            assert!(matches!(
                outcome,
                JobExecutionResult::ReversibleWorkCompleted
            ));
            written
        };

        let directory = staging.path();
        let split = contract.frame_count / 2;
        let (left, right) = thread::scope(|scope| {
            let right = scope.spawn(|| encode(directory, split..contract.frame_count, bytes));
            let left = encode(directory, 0..split, bytes);
            (left, right.join().unwrap())
        });
        let expected = encode(control.path(), 0..contract.frame_count, 0);
        assert_eq!(
            left.iter().chain(right.iter()).collect::<Vec<_>>(),
            expected.iter().collect::<Vec<_>>()
        );
        // Completion and synchronization can be observed out of frame order.
        for name in right.iter().chain(left.iter()) {
            staging.schedule_file_sync(name);
        }
        for directory in [staging.path(), control.path()] {
            crate::image_sequence::validate_and_write_manifest(directory, contract, &cancel, &cpu)
                .unwrap();
        }
        assert!(!target.exists());
        staging.publish_create_new().unwrap();
        for name in expected {
            assert_eq!(
                std::fs::read(target.join(&name)).unwrap(),
                std::fs::read(control.path().join(&name)).unwrap(),
            );
        }
        assert_eq!(
            std::fs::read(target.join("manifest.json")).unwrap(),
            std::fs::read(control.path().join("manifest.json")).unwrap(),
        );
    }

    #[test]
    fn exr_encode_ahead_settles_failed_and_cancelled_work_without_publication() {
        let parent = tempfile::tempdir().unwrap();
        let target = parent.path().join("output");
        let pixels = ExportFrameContract::FloatMasterRgba32;
        let contract = exr_contract(ImageSequenceFormat::OpenExrFloat);
        let bytes = pixels.canvas_len(contract.width, contract.height);
        for cancel_in_flight in [false, true] {
            let cancel = ExecutionCancellationToken::new();
            let mut staging =
                OwnedPublicationDirectory::create_sibling(&target, "exr-ahead").unwrap();
            let staging_path = staging.path().to_owned();
            if !cancel_in_flight {
                std::fs::create_dir(staging.path().join(frame_file_name(0, contract.format)))
                    .unwrap();
            }
            let outcome = with_native_image_sink(
                NativeImageDestination {
                    directory: &staging_path,
                    frame_indices: 0..contract.frame_count,
                    on_written: &mut |name| staging.schedule_file_sync(name),
                },
                contract,
                pixels,
                &cancel,
                TimelineCompositeScratch::default().cpu_visual_execution_lease(),
                bytes,
                |sink| {
                    assert!(sink.ahead.is_some());
                    let mut canvas = vec![0; bytes];
                    sink.write(0, &mut canvas).unwrap();
                    if cancel_in_flight {
                        cancel.cancel();
                    }
                    sink.write(1, &mut canvas).unwrap_err()
                },
            );
            if cancel_in_flight {
                assert!(matches!(outcome, JobExecutionResult::Cancelled));
            } else {
                assert!(matches!(outcome, JobExecutionResult::Failed(error)
                    if error.contains("cannot create OpenEXR frame")));
            }
            assert!(!staging_path.join(frame_file_name(1, contract.format)).exists());
            drop(staging);
            assert!(!staging_path.exists());
            assert!(!target.exists());
        }
    }
}

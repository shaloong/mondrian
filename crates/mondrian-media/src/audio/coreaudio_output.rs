//! Named output only. A separate probe cannot prove the map of a CPAL stream.
use super::{
    callback_tail_playback_delay,
    cpal_output::{coreaudio_clock::CoreAudioHostClock, fill_output},
    RealtimeAudioCallbackControl, RealtimeAudioOutputContract, RealtimeAudioOutputOpenFailure,
    RealtimeAudioOutputOpenFailureCode as Code, RealtimeAudioOutputTelemetry,
};
use crossbeam_queue::ArrayQueue;
use mondrian_core::{AudioChannelLayout, AudioChannelPosition};
use std::{
    ffi::{c_char, c_void, CString},
    ptr,
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn mondrian_hal_create(
        uid: *const c_char,
        channels: u32,
        rate: f64,
        out: *mut *mut c_void,
    ) -> i32;
    fn mondrian_hal_order(unit: *mut c_void, labels: *mut u32, preferred: *mut u32) -> i32;
    fn mondrian_hal_prepare(
        unit: *mut c_void,
        map: *const i32,
        frames: *mut u32,
        context: *const c_void,
        fill: unsafe extern "C" fn(*const c_void, *mut f32, u32, u64, u32),
        failed: unsafe extern "C" fn(*const c_void),
    ) -> i32;
    fn mondrian_hal_start(unit: *mut c_void) -> i32;
    fn mondrian_hal_dispose(unit: *mut c_void) -> i32;
}

// AudioChannelLabel values from CoreAudioBaseTypes.h. MPEG Ls/Rs are
// distinct from Rls/Rrs. Never infer a back pair from the channel count.
fn position(label: u32) -> Option<AudioChannelPosition> {
    use AudioChannelPosition::*;
    Some(match label {
        1 => FrontLeft,
        2 => FrontRight,
        3 => FrontCenter,
        4 => LowFrequencyEffects,
        5 | 55 => SideLeft,
        6 | 56 => SideRight,
        7 => FrontLeftOfCenter,
        8 => FrontRightOfCenter,
        9 => BackCenter,
        12 => TopCenter,
        13 => TopFrontLeft,
        14 => TopFrontCenter,
        15 => TopFrontRight,
        16 | 52 => TopBackLeft,
        17 | 53 => TopBackCenter,
        18 | 54 => TopBackRight,
        33 | 63 => BackLeft,
        34 | 64 => BackRight,
        35 => WideLeft,
        36 => WideRight,
        37 => LowFrequencyEffects2,
        49 => TopSideLeft,
        51 => TopSideRight,
        _ => return None,
    })
}

fn channel_map(
    layout: AudioChannelLayout,
    actual: &[u32],
    preferred: &[u32],
) -> Result<Vec<i32>, String> {
    let set = layout.speaker_set().ok_or("expected named positions")?;
    if actual.len() != layout.channel_count() || preferred.len() != actual.len() {
        return Err("CoreAudio layout extent changed".into());
    }
    let mut map = Vec::with_capacity(actual.len());
    for (index, (&label, &hint)) in actual.iter().zip(preferred).enumerate() {
        let destination = position(label)
            .ok_or_else(|| format!("unproven AUHAL output {index}, label {label}"))?;
        // Unknown is absence of a preference. Unused, discrete, coordinates
        // and conflicting known labels cannot confirm a named destination.
        if hint != u32::MAX && position(hint) != Some(destination) {
            return Err(format!(
                "CoreAudio output {index}: AUHAL label {label}, preferred {hint}"
            ));
        }
        let source = set
            .positions()
            .position(|value| value == destination)
            .ok_or_else(|| format!("unexpected AUHAL speaker {destination:?}"))?
            as i32;
        if map.contains(&source) {
            return Err(format!("duplicate AUHAL speaker {destination:?}"));
        }
        map.push(source);
    }
    Ok(map)
}

struct Callback {
    queue: Arc<ArrayQueue<f32>>,
    control: Arc<RealtimeAudioCallbackControl>,
    telemetry: Arc<RealtimeAudioOutputTelemetry>,
    clock: CoreAudioHostClock,
    rate: u32,
    channels: usize,
}

unsafe extern "C" fn failed(context: *const c_void) {
    // SAFETY: listener delivery is detached and drained before releasing this Arc.
    unsafe { &*context.cast::<Callback>() }
        .telemetry
        .stream_failed
        .store(true, Ordering::Release);
}

unsafe extern "C" fn render(
    context: *const c_void,
    data: *mut f32,
    frames: u32,
    ticks: u64,
    latency: u32,
) {
    let now = Instant::now();
    // SAFETY: the unit owns this interleaved, aligned Float32 buffer exclusively
    // for the render call. The C adapter checks its exact byte count and layout.
    let state = unsafe { &*context.cast::<Callback>() };
    let samples = unsafe { std::slice::from_raw_parts_mut(data, frames as usize * state.channels) };
    let duration = |frames: u32| {
        callback_tail_playback_delay(Duration::ZERO, frames as usize, state.rate).ok()
    };
    let timing = duration(latency)
        .and_then(|lead| state.clock.observe_native(ticks, lead, duration(frames)?, now));
    fill_output(
        samples,
        state.channels,
        &state.queue,
        &state.control,
        &state.telemetry,
        now,
        timing,
    );
}

pub(super) struct NamedStream {
    unit: *mut c_void,
    callback: Arc<Callback>,
}

impl Drop for NamedStream {
    fn drop(&mut self) {
        // SAFETY: this sole owner also disposes partially initialized units.
        // A failed disposal provides no fence against further native callbacks.
        if !self.unit.is_null() && unsafe { mondrian_hal_dispose(self.unit) } != 0 {
            self.callback.telemetry.stream_failed.store(true, Ordering::Release);
            std::mem::forget(Arc::clone(&self.callback));
            eprintln!("AUHAL disposal failed, retaining the callback for native safety");
        }
    }
}

impl NamedStream {
    pub(super) fn start(
        uid: &str,
        contract: RealtimeAudioOutputContract,
        rate: u32,
        queue: Arc<ArrayQueue<f32>>,
        control: Arc<RealtimeAudioCallbackControl>,
        telemetry: Arc<RealtimeAudioOutputTelemetry>,
    ) -> Result<(Self, u32), RealtimeAudioOutputOpenFailure> {
        let error =
            |code, detail| RealtimeAudioOutputOpenFailure::after_selection(code, contract, detail);
        let check = |status: i32, code, operation: &str| {
            if status == 0 {
                Ok(())
            } else {
                Err(error(
                    code,
                    format!("AUHAL {operation} failed with OSStatus {status}"),
                ))
            }
        };
        let uid = CString::new(uid).map_err(|e| error(Code::InvalidDeviceId, e.to_string()))?;
        let clock =
            CoreAudioHostClock::new().map_err(|e| error(Code::StreamBuildFailed, e.to_string()))?;
        let channels = contract.channel_layout.channel_count();
        let mut stream = Self {
            unit: ptr::null_mut(),
            callback: Arc::new(Callback { queue, control, telemetry, clock, rate, channels }),
        };
        // SAFETY: the UID is borrowed only for creation. Even on failure the
        // out-pointer is either null or a uniquely owned disposable handle.
        let status = unsafe {
            mondrian_hal_create(
                uid.as_ptr(),
                channels as u32,
                f64::from(rate),
                &mut stream.unit,
            )
        };
        check(status, Code::StreamBuildFailed, "device binding")?;
        let read_map = || {
            let mut actual = vec![0; channels];
            let mut preferred = vec![0; channels];
            // SAFETY: both buffers have the channel count supplied at creation.
            let status = unsafe {
                mondrian_hal_order(stream.unit, actual.as_mut_ptr(), preferred.as_mut_ptr())
            };
            check(status, Code::ChannelSemanticsUnproven, "channel order")?;
            channel_map(contract.channel_layout, &actual, &preferred)
                .map_err(|detail| error(Code::ChannelSemanticsUnproven, detail))
        };
        let map = read_map()?;
        let mut frames = 0;
        // SAFETY: prepare copies the permutation. The heap allocation backing
        // context outlives the callbacks through disposal on every return path.
        let status = unsafe {
            mondrian_hal_prepare(
                stream.unit,
                map.as_ptr(),
                &mut frames,
                Arc::as_ptr(&stream.callback).cast(),
                render,
                failed,
            )
        };
        check(
            status,
            Code::ChannelSemanticsUnproven,
            "initialize and verify channel map",
        )?;
        if read_map()? != map {
            return Err(error(
                Code::ChannelSemanticsUnproven,
                "AUHAL order changed during initialization".into(),
            ));
        }
        // SAFETY: callbacks, device, format and map are now installed and verified.
        check(
            unsafe { mondrian_hal_start(stream.unit) },
            Code::StreamStartFailed,
            "start",
        )?;
        Ok((stream, frames))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpal::traits::{DeviceTrait, HostTrait};

    #[test]
    fn actual_order_is_authoritative_and_conflicts_fail_closed() {
        let stereo = AudioChannelLayout::Stereo;
        let unknown = u32::MAX;
        assert_eq!(channel_map(stereo, &[2, 1], &[unknown, 1]).unwrap(), [1, 0]);
        for (unit, preferred) in [
            ([1, 2], [2, 1]),
            ([1, unknown], [1, 2]),
            ([1, 1], [unknown; 2]),
            ([1, 2], [1, 0]),
            ([1, 2], [1, 0x10000]),
        ] {
            assert!(channel_map(stereo, &unit, &preferred).is_err());
        }
        assert!(channel_map(stereo, &[1], &[1]).is_err());
    }

    #[test]
    fn apple_expands_tagged_and_bitmap_orders_before_mapping() {
        unsafe extern "C" {
            fn mondrian_hal_labels(
                layout: *const c_void,
                bytes: u32,
                channels: u32,
                out: *mut u32,
            ) -> i32;
        }
        let expand = |header: [u32; 3], count: usize| {
            let mut labels = vec![0; count];
            // SAFETY: AudioChannelLayout's fixed header is tag, bitmap, count.
            // The adapter bounds all reads by bytes and all writes by count.
            let status = unsafe {
                mondrian_hal_labels(
                    header.as_ptr().cast(),
                    std::mem::size_of_val(&header) as u32,
                    count as u32,
                    labels.as_mut_ptr(),
                )
            };
            (status == 0).then_some(labels)
        };
        // CoreAudioBaseTypes.h: MPEG_5_1_A, WAVE_5_1_B, MPEG_7_1_C, WAVE_7_1.
        for (tag, expected) in [
            (121, &[1, 2, 3, 4, 5, 6][..]),
            (187, &[1, 2, 3, 4, 33, 34]),
            (128, &[1, 2, 3, 4, 5, 6, 33, 34]),
            (189, &[1, 2, 3, 4, 33, 34, 5, 6]),
        ] {
            let count = expected.len();
            let layout = [tag << 16 | count as u32, 0, 0];
            assert_eq!(expand(layout, count).unwrap(), expected);
            assert!(expand(layout, count - 1).is_none());
        }
        assert_eq!(expand([1 << 16, 0x3f, 0], 6).unwrap(), [1, 2, 3, 4, 5, 6]);
        assert!(expand([0, 0, 2], 2).is_none(), "missing descriptions");
    }

    #[test]
    fn mpeg_side_and_rear_pairs_preserve_distinct_program_positions() {
        let mpeg = [1, 2, 3, 4, 5, 6, 33, 34];
        assert_eq!(
            channel_map(AudioChannelLayout::Surround71, &mpeg, &[u32::MAX; 8]).unwrap(),
            [0, 1, 2, 3, 6, 7, 4, 5]
        );
        let side = &mpeg[..6];
        assert!(channel_map(AudioChannelLayout::Surround51Back, side, side).is_err());
        assert!(channel_map(AudioChannelLayout::Surround51Side, side, side).is_ok());
    }

    #[test]
    #[ignore = "requires a default stereo CoreAudio device, starts silent AUHAL callbacks"]
    fn bound_stereo_unit_renders_and_retires_on_the_selected_device() {
        use super::super::{RealtimeAudioOutputActivation, RealtimeAudioOutputActivationOutcome};
        use crate::audio_device::{prepare_realtime_audio_output, RealtimeAudioChannelSemantics};
        use std::sync::atomic::AtomicU64;
        let device = cpal::default_host().default_output_device().unwrap();
        let rate = device.default_output_config().unwrap().sample_rate();
        let mut contract =
            prepare_realtime_audio_output(&Default::default(), rate, AudioChannelLayout::Stereo)
                .unwrap()
                .evidence
                .contract;
        assert_eq!(
            contract.channel_semantics,
            RealtimeAudioChannelSemantics::StereoConvention
        );
        // Exercise the named adapter without changing normal stereo selection.
        contract.channel_semantics = RealtimeAudioChannelSemantics::MacCoreAudioSpeakerMap;
        for _ in 0..2 {
            let telemetry = Arc::new(RealtimeAudioOutputTelemetry::new().unwrap());
            let control = Arc::new(RealtimeAudioCallbackControl::new());
            let queue = Arc::new(ArrayQueue::new(
                rate as usize * contract.channel_layout.channel_count(),
            ));
            for _ in 0..queue.capacity() {
                queue.push(0.0).unwrap();
            }
            let (stream, frames) = NamedStream::start(
                device.id().unwrap().id(),
                contract,
                rate,
                Arc::clone(&queue),
                Arc::clone(&control),
                Arc::clone(&telemetry),
            )
            .unwrap();
            assert!(frames > 0);
            let until = Instant::now() + Duration::from_secs(2);
            while telemetry.callback_count.load(Ordering::Acquire) < 4 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            let token =
                control.request_deactivation(telemetry.stream_generation, &telemetry).unwrap();
            let activated = AtomicU64::new(0);
            loop {
                assert!(Instant::now() < until);
                let activation = RealtimeAudioOutputActivation {
                    observed_callback_count: telemetry.callback_count.load(Ordering::Acquire),
                    discarded_frames: 0,
                    discard_through: 0,
                };
                if control
                    .activate_with_preparation(token, activation, &telemetry, &activated, || Ok(()))
                    .unwrap()
                    == RealtimeAudioOutputActivationOutcome::Activated
                {
                    break;
                }
                std::thread::yield_now();
            }
            while telemetry.active_callback_consumed_frames.load(Ordering::Acquire) == 0
                && Instant::now() < until
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(stream);
            let active = telemetry.active_callback_consumed_frames.load(Ordering::Acquire);
            assert!(active > 0);
            assert_eq!(
                queue.capacity() - queue.len(),
                active as usize * contract.channel_layout.channel_count()
            );
            assert_eq!(telemetry.underrun_frames.load(Ordering::Acquire), 0);
            let count = telemetry.callback_count.load(Ordering::Acquire);
            assert!(count >= 4);
            assert!(telemetry.inactive_callback_frames.load(Ordering::Acquire) > 0);
            assert!(!telemetry.stream_failed.load(Ordering::Acquire));
            std::thread::sleep(Duration::from_millis(40));
            assert_eq!(telemetry.callback_count.load(Ordering::Acquire), count);
            assert_eq!(Arc::strong_count(&telemetry), 1);
        }
    }
}

//! ALSA named output. The configured stream supplies both the speaker map and PCM timing.

use super::{
    callback_tail_playback_delay, RealtimeAudioCallbackControl, RealtimeAudioOutputTelemetry,
};
use crate::audio_device::{
    RealtimeAudioOutputContract, RealtimeAudioOutputOpenFailure,
    RealtimeAudioOutputOpenFailureCode, RealtimeAudioSampleFormat,
};
use alsa_sys as ffi;
use cpal::{FromSample, Sample};
use crossbeam_queue::ArrayQueue;
use mondrian_core::AudioChannelPosition;
use std::ffi::CString;
use std::io;
use std::ptr::NonNull;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use RealtimeAudioOutputOpenFailureCode::{
    ChannelSemanticsUnproven, SampleFormatUnsupported, StreamBuildFailed, StreamStartFailed,
};

const REQUESTED_LATENCY_US: u32 = 60_000;
const WAIT_MS: i32 = 20;
const WAIT: Duration = Duration::from_millis(WAIT_MS as u64);

pub(super) struct LinuxAlsaNamedOutputStream {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LinuxAlsaNamedOutputStream {
    pub(super) fn start(
        pcm_name: &str,
        contract: RealtimeAudioOutputContract,
        stream_rate: u32,
        queue: Arc<ArrayQueue<f32>>,
        callback: Arc<RealtimeAudioCallbackControl>,
        telemetry: Arc<RealtimeAudioOutputTelemetry>,
    ) -> Result<(Self, u32), RealtimeAudioOutputOpenFailure> {
        let format = alsa_format(contract.sample_format)
            .ok_or_else(|| failure(contract, SampleFormatUnsupported, "no native ALSA encoding"))?;
        let mut pcm = Pcm::open(pcm_name, contract.channels(), stream_rate, format)
            .map_err(|error| failure(contract, StreamBuildFailed, error.to_string()))?;
        let speakers = contract.channel_layout.speaker_set().ok_or_else(|| {
            failure(
                contract,
                ChannelSemanticsUnproven,
                "missing named speaker layout",
            )
        })?;
        let order = pcm
            .negotiate_speakers(speakers.positions())
            .map_err(|detail| failure(contract, ChannelSemanticsUnproven, detail))?;
        let (buffer_frames, period_frames) = pcm
            .extents()
            .map_err(|error| failure(contract, StreamBuildFailed, error.to_string()))?;
        let playback = Playback {
            pcm,
            contract,
            stream_rate,
            order,
            buffer_frames,
            period_frames,
            queue,
            callback,
            telemetry,
        };
        match contract.sample_format {
            RealtimeAudioSampleFormat::F32 => playback.start::<f32>(),
            RealtimeAudioSampleFormat::F64 => playback.start::<f64>(),
            RealtimeAudioSampleFormat::I8 => playback.start::<i8>(),
            RealtimeAudioSampleFormat::I16 => playback.start::<i16>(),
            RealtimeAudioSampleFormat::I32 => playback.start::<i32>(),
            RealtimeAudioSampleFormat::U8 => playback.start::<u8>(),
            RealtimeAudioSampleFormat::U16 => playback.start::<u16>(),
            RealtimeAudioSampleFormat::U32 => playback.start::<u32>(),
            _ => Err(failure(
                contract,
                SampleFormatUnsupported,
                "no native ALSA sample conversion",
            )),
        }
    }
}

impl Drop for LinuxAlsaNamedOutputStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Playback {
    pcm: Pcm,
    contract: RealtimeAudioOutputContract,
    stream_rate: u32,
    order: Vec<usize>,
    buffer_frames: u32,
    period_frames: usize,
    queue: Arc<ArrayQueue<f32>>,
    callback: Arc<RealtimeAudioCallbackControl>,
    telemetry: Arc<RealtimeAudioOutputTelemetry>,
}

impl Playback {
    fn start<T: Sample + FromSample<f32> + Send + 'static>(
        self,
    ) -> Result<(LinuxAlsaNamedOutputStream, u32), RealtimeAudioOutputOpenFailure> {
        let contract = self.contract;
        let samples = self
            .period_frames
            .checked_mul(self.order.len())
            .ok_or_else(|| failure(contract, StreamBuildFailed, "ALSA period extent overflowed"))?;
        let silence = T::from_sample(0.0);
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(samples)
            .map_err(|error| failure(contract, StreamBuildFailed, error.to_string()))?;
        buffer.resize(samples, silence);
        let stop = Arc::new(AtomicBool::new(false));
        let buffer_frames = self.buffer_frames;
        let mut remaining = buffer_frames as usize;
        while remaining != 0 {
            let frames = remaining.min(self.period_frames);
            self.pcm
                .write(
                    &buffer[..frames * self.order.len()],
                    self.order.len(),
                    &stop,
                    WAIT,
                )
                .map_err(|error| failure(contract, StreamStartFailed, error.to_string()))?;
            remaining -= frames;
        }
        self.pcm
            .start()
            .map_err(|error| failure(contract, StreamStartFailed, error.to_string()))?;
        let worker_stop = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("mondrian-alsa-output".into())
            .spawn(move || self.run(buffer, silence, &worker_stop))
            .map_err(|error| failure(contract, StreamStartFailed, error.to_string()))?;
        Ok((
            LinuxAlsaNamedOutputStream { stop, thread: Some(thread) },
            buffer_frames,
        ))
    }

    fn run<T: Sample + FromSample<f32>>(&self, mut buffer: Vec<T>, silence: T, stop: &AtomicBool) {
        let sample_rate = self.stream_rate;
        let write_budget =
            callback_tail_playback_delay(Duration::ZERO, self.buffer_frames as usize, sample_rate)
                .unwrap_or(WAIT)
                .max(WAIT);
        while !stop.load(Ordering::Acquire) {
            if let Err(error) = self.transfer(&mut buffer, silence, write_budget, stop) {
                if !stop.load(Ordering::Acquire) {
                    self.telemetry.stream_failed.store(true, Ordering::Release);
                    tracing::warn!(%error, "ALSA named output stopped");
                }
                break;
            }
        }
    }

    fn transfer<T: Sample + FromSample<f32>>(
        &self,
        buffer: &mut [T],
        silence: T,
        write_budget: Duration,
        stop: &AtomicBool,
    ) -> io::Result<()> {
        let ready = self.pcm.wait()?;
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        // A disconnected PCM may keep timing out without a poll error.
        // Refresh its status even then so an XRUN reaches stream_failed.
        // A timeout alone says nothing about the health of a slow device.
        let frames = self.pcm.available()?.min(self.period_frames);
        if !ready || frames == 0 {
            return Ok(());
        }
        let channels = self.order.len();
        let output = &mut buffer[..frames * channels];
        let active = self.callback.begin_callback_block(&self.telemetry);
        let mut missing = 0;
        if active {
            for frame in output.chunks_exact_mut(channels) {
                for &device_channel in &self.order {
                    frame[device_channel] = match self.queue.pop() {
                        Some(sample) => T::from_sample(sample.clamp(-1.0, 1.0)),
                        None => {
                            missing += 1;
                            silence
                        }
                    };
                }
            }
        } else {
            output.fill(silence);
        }
        let result = (|| {
            self.pcm.write(output, channels, stop, write_budget)?;
            // ALSA reports delay through the tail accepted by this write.
            let sampled_at = Instant::now();
            let queued = self.pcm.delay()?;
            let to_duration = |frames| {
                callback_tail_playback_delay(Duration::ZERO, frames, self.stream_rate)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
            };
            let delay = to_duration(queued)?;
            let uncertainty = sampled_at.elapsed().saturating_add(to_duration(1)?);
            self.telemetry.record_callback(
                sampled_at,
                active,
                frames,
                missing / channels,
                delay,
                uncertainty,
                None,
            );
            Ok(())
        })();
        self.callback.finish_callback_block(active, &self.telemetry);
        result
    }
}

struct Pcm(NonNull<ffi::snd_pcm_t>);

// SAFETY: this handle has one owner. It moves to the render thread after
// configuration, with no concurrent native access or borrowed pointers.
unsafe impl Send for Pcm {}

impl Pcm {
    fn open(
        name: &str,
        channels: u8,
        stream_rate: u32,
        format: ffi::snd_pcm_format_t,
    ) -> io::Result<Self> {
        let name = CString::new(name)?;
        let mut raw = std::ptr::null_mut();
        // SAFETY: ALSA writes the handle through a live out pointer. The name
        // remains valid for the complete open and the PCM is nonblocking.
        status(unsafe {
            ffi::snd_pcm_open(
                &mut raw,
                name.as_ptr(),
                ffi::SND_PCM_STREAM_PLAYBACK,
                ffi::SND_PCM_NONBLOCK,
            )
        })?;
        let pcm =
            Self(NonNull::new(raw).ok_or_else(|| io::Error::other("ALSA returned no handle"))?);
        // SAFETY: pcm is exclusively owned. The selected rate is requested
        // without ALSA soft resampling and the samples are interleaved.
        status(unsafe {
            ffi::snd_pcm_set_params(
                pcm.0.as_ptr(),
                format,
                ffi::SND_PCM_ACCESS_RW_INTERLEAVED,
                u32::from(channels),
                stream_rate,
                0,
                REQUESTED_LATENCY_US,
            )
        })?;
        Ok(pcm)
    }

    fn channel_positions(&self, expected: usize) -> Result<Vec<u32>, &'static str> {
        // SAFETY: ALSA returns an owned variable-sized map for this configured handle.
        let map = NonNull::new(unsafe { ffi::snd_pcm_get_chmap(self.0.as_ptr()) })
            .ok_or("ALSA supplied no speaker map for the opened PCM")?;
        // SAFETY: the non-null allocation includes the channel count and that
        // many position words. Validate the count before copying any positions.
        let positions = unsafe {
            let count = (*map.as_ptr()).channels as usize;
            let result = (count == expected)
                .then(|| std::slice::from_raw_parts((*map.as_ptr()).pos.as_ptr(), count).to_vec());
            libc::free(map.as_ptr().cast());
            result
        };
        positions.ok_or("ALSA speaker map differs from the negotiated channel count")
    }

    fn negotiate_speakers(
        &mut self,
        canonical: impl Iterator<Item = AudioChannelPosition>,
    ) -> Result<Vec<usize>, String> {
        let requested = canonical
            .map(|position| alsa_position(position).ok_or("ALSA has no equivalent named speaker"))
            .collect::<Result<Vec<_>, _>>()?;
        let current = self.channel_positions(requested.len())?;
        if let Some(order) = speaker_order(&current, &requested)? {
            // Preserve a valid device order. No map writes for permutations.
            return Ok(order);
        }

        // Some virtual PCMs enumerate only their default map, but accept a
        // different set of speakers on the prepared stream. Never substitute
        // rear for side or treat a successful write as proof of the new map.
        const {
            assert!(std::mem::offset_of!(ffi::snd_pcm_chmap_t, pos) == size_of::<u32>());
            assert!(align_of::<ffi::snd_pcm_chmap_t>() == align_of::<u32>());
        }
        let mut map = Vec::with_capacity(1 + requested.len());
        map.push(requested.len() as u32);
        // A prepared PCM can retain the original sample slots even when its
        // advertised port order changes. Keep every shared speaker in place.
        let mut missing = requested.iter().filter(|p| !current.contains(p));
        for position in &current {
            map.push(if requested.contains(position) {
                *position
            } else {
                *missing.next().ok_or("inconsistent ALSA speaker sets")?
            });
        }
        // SAFETY: snd_pcm_chmap_t is the u32 count followed by that many u32
        // positions. ALSA borrows it synchronously on the exclusively owned PCM,
        // after set_params and before priming can start playback.
        status(unsafe { ffi::snd_pcm_set_chmap(self.0.as_ptr(), map.as_ptr().cast()) })
            .map_err(|error| format!("ALSA cannot select the requested speaker map: {error}"))?;
        let actual = self.channel_positions(requested.len())?;
        if actual != map[1..] {
            return Err("ALSA did not apply the requested speaker map".to_owned());
        }
        speaker_order(&actual, &requested)?
            .ok_or_else(|| "negotiated ALSA map omits a requested position".to_owned())
    }

    fn extents(&self) -> io::Result<(u32, usize)> {
        let (mut buffer, mut period) = (0, 0);
        // SAFETY: output integers and configured PCM are live throughout the call.
        status(unsafe { ffi::snd_pcm_get_params(self.0.as_ptr(), &mut buffer, &mut period) })?;
        if period == 0 || period > buffer {
            return Err(io::Error::other("invalid ALSA buffer and period"));
        }
        Ok((
            u32::try_from(buffer).map_err(io::Error::other)?,
            usize::try_from(period).map_err(io::Error::other)?,
        ))
    }

    fn start(&self) -> io::Result<()> {
        // SAFETY: one initialized playback handle, accessed by its sole owner.
        if unsafe { ffi::snd_pcm_state(self.0.as_ptr()) } != ffi::SND_PCM_STATE_RUNNING {
            status(unsafe { ffi::snd_pcm_start(self.0.as_ptr()) })?;
        }
        Ok(())
    }

    fn wait(&self) -> io::Result<bool> {
        // SAFETY: the exclusive handle is open. Keep the wait bounded for shutdown.
        let result = unsafe { ffi::snd_pcm_wait(self.0.as_ptr(), WAIT_MS) };
        if result == -libc::EINTR {
            return Ok(false);
        }
        status(result)?;
        Ok(result != 0)
    }

    fn available(&self) -> io::Result<usize> {
        // SAFETY: the handle is configured for this single reader/writer.
        let available = unsafe { ffi::snd_pcm_avail_update(self.0.as_ptr()) };
        if available < 0 {
            status(available as i32)?;
        }
        usize::try_from(available).map_err(io::Error::other)
    }

    fn delay(&self) -> io::Result<usize> {
        let (mut available, mut delay) = (0, 0);
        // SAFETY: ALSA writes both frame counts into live local variables.
        status(unsafe { ffi::snd_pcm_avail_delay(self.0.as_ptr(), &mut available, &mut delay) })?;
        // ALSA can report a negative playback delay when the buffer has underrun.
        usize::try_from(delay).map_err(io::Error::other)
    }

    fn write<T>(
        &self,
        mut samples: &[T],
        channels: usize,
        stop: &AtomicBool,
        budget: Duration,
    ) -> io::Result<()> {
        let deadline = Instant::now() + budget;
        while !samples.is_empty() {
            if stop.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let frames = samples.len() / channels;
            // SAFETY: samples contain complete interleaved frames of the exact
            // configured scalar representation and outlive this synchronous call.
            let n = unsafe {
                ffi::snd_pcm_writei(self.0.as_ptr(), samples.as_ptr().cast(), frames as _)
            };
            if n > 0 {
                if n as usize > frames {
                    return Err(io::Error::other("ALSA wrote beyond the submitted extent"));
                }
                samples = &samples[n as usize * channels..];
                continue;
            }
            if n < 0
                && n != -ffi::snd_pcm_sframes_t::from(libc::EAGAIN)
                && n != -ffi::snd_pcm_sframes_t::from(libc::EINTR)
            {
                return Err(io::Error::from_raw_os_error(-n as i32));
            }
            self.wait()?;
        }
        Ok(())
    }
}

impl Drop for Pcm {
    fn drop(&mut self) {
        // SAFETY: this owner closes the handle once, with no native work in flight.
        unsafe {
            ffi::snd_pcm_close(self.0.as_ptr());
        }
    }
}

fn status(code: i32) -> io::Result<()> {
    if code < 0 {
        Err(io::Error::from_raw_os_error(-code))
    } else {
        Ok(())
    }
}

fn failure(
    contract: RealtimeAudioOutputContract,
    code: RealtimeAudioOutputOpenFailureCode,
    detail: impl Into<String>,
) -> RealtimeAudioOutputOpenFailure {
    RealtimeAudioOutputOpenFailure::after_selection(code, contract, detail)
}

// None means a well-formed map for a different speaker set. Malformed,
// phase-inverted and driver-specific positions must not trigger a map write.
fn speaker_order(positions: &[u32], requested: &[u32]) -> Result<Option<Vec<usize>>, &'static str> {
    if positions.len() != requested.len() {
        return Err("ALSA speaker map has an unexpected length");
    }
    for (index, position) in positions.iter().enumerate() {
        if !(ffi::SND_CHMAP_MONO..=ffi::SND_CHMAP_LAST).contains(position) {
            return Err("ALSA speaker map has an unknown or flagged position");
        }
        if positions[..index].contains(position) {
            return Err("ALSA speaker map repeats a position");
        }
    }
    Ok(requested
        .iter()
        .map(|target| positions.iter().position(|p| p == target))
        .collect())
}

fn alsa_position(position: AudioChannelPosition) -> Option<u32> {
    use AudioChannelPosition::*;
    Some(match position {
        Mono => ffi::SND_CHMAP_MONO,
        FrontLeft => ffi::SND_CHMAP_FL,
        FrontRight => ffi::SND_CHMAP_FR,
        FrontCenter => ffi::SND_CHMAP_FC,
        LowFrequencyEffects => ffi::SND_CHMAP_LFE,
        BackLeft => ffi::SND_CHMAP_RL,
        BackRight => ffi::SND_CHMAP_RR,
        FrontLeftOfCenter => ffi::SND_CHMAP_FLC,
        FrontRightOfCenter => ffi::SND_CHMAP_FRC,
        BackCenter => ffi::SND_CHMAP_RC,
        SideLeft => ffi::SND_CHMAP_SL,
        SideRight => ffi::SND_CHMAP_SR,
        TopCenter => ffi::SND_CHMAP_TC,
        TopFrontLeft => ffi::SND_CHMAP_TFL,
        TopFrontCenter => ffi::SND_CHMAP_TFC,
        TopFrontRight => ffi::SND_CHMAP_TFR,
        TopBackLeft => ffi::SND_CHMAP_TRL,
        TopBackCenter => ffi::SND_CHMAP_TRC,
        TopBackRight => ffi::SND_CHMAP_TRR,
        WideLeft => ffi::SND_CHMAP_FLW,
        WideRight => ffi::SND_CHMAP_FRW,
        TopSideLeft => ffi::SND_CHMAP_TSL,
        TopSideRight => ffi::SND_CHMAP_TSR,
        LowFrequencyEffects2 => return None,
    })
}

fn alsa_format(format: RealtimeAudioSampleFormat) -> Option<ffi::snd_pcm_format_t> {
    use RealtimeAudioSampleFormat::*;
    let native = |le, be| {
        if cfg!(target_endian = "little") {
            le
        } else {
            be
        }
    };
    Some(match format {
        F32 => native(ffi::SND_PCM_FORMAT_FLOAT_LE, ffi::SND_PCM_FORMAT_FLOAT_BE),
        F64 => native(
            ffi::SND_PCM_FORMAT_FLOAT64_LE,
            ffi::SND_PCM_FORMAT_FLOAT64_BE,
        ),
        I8 => ffi::SND_PCM_FORMAT_S8,
        I16 => native(ffi::SND_PCM_FORMAT_S16_LE, ffi::SND_PCM_FORMAT_S16_BE),
        I32 => native(ffi::SND_PCM_FORMAT_S32_LE, ffi::SND_PCM_FORMAT_S32_BE),
        U8 => ffi::SND_PCM_FORMAT_U8,
        U16 => native(ffi::SND_PCM_FORMAT_U16_LE, ffi::SND_PCM_FORMAT_U16_BE),
        U32 => native(ffi::SND_PCM_FORMAT_U32_LE, ffi::SND_PCM_FORMAT_U32_BE),
        I24 | I64 | U64 => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{
        AudioBuffer, RealtimeAudioOutput, RealtimeAudioOutputActivation,
        RealtimeAudioOutputActivationOutcome, RealtimeAudioOutputHandle,
    };
    use crate::audio_device::{RealtimeAudioChannelSemantics, RealtimeAudioOutputDeviceSelection};
    use mondrian_core::AudioChannelLayout;
    use std::path::PathBuf;

    #[test]
    fn only_a_valid_different_speaker_set_needs_negotiation() {
        use ffi::{SND_CHMAP_FL as FL, SND_CHMAP_FR as FR, SND_CHMAP_RL as RL, SND_CHMAP_SL as SL};
        let request = [FL, FR, SL];
        assert_eq!(
            speaker_order(&[SL, FL, FR], &request),
            Ok(Some(vec![1, 2, 0]))
        );
        assert_eq!(speaker_order(&[FL, FR, RL], &request), Ok(None));
        for invalid in [
            FL,
            ffi::SND_CHMAP_UNKNOWN,
            ffi::SND_CHMAP_NA,
            SL | (1 << 16),
        ] {
            assert!(speaker_order(&[FL, FR, invalid], &request).is_err());
        }
        assert!(speaker_order(&[FL, FR], &request).is_err());
    }

    fn play_input(handle: &mut RealtimeAudioOutputHandle, input: &AudioBuffer) {
        let token = handle.deactivate().unwrap();
        handle.enqueue(input).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            assert!(
                Instant::now() < deadline,
                "virtual device activation never committed"
            );
            let activation = RealtimeAudioOutputActivation {
                observed_callback_count: handle.snapshot().callback_count,
                discarded_frames: 0,
                discard_through: 0,
            };
            if handle.activate_after_discard(token, activation).unwrap()
                == RealtimeAudioOutputActivationOutcome::Activated
            {
                break;
            }
        }
        loop {
            let snapshot = handle.snapshot();
            assert!(!snapshot.stream_failed);
            if snapshot.active_callback_consumed_frames > 0 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "virtual device did not consume PCM"
            );
            thread::yield_now();
        }
    }

    #[test]
    #[ignore = "requires a private PipeWire server restarted as stereo by the lab"]
    fn lost_named_stream_retires_before_stereo_reopen() {
        let lab = PathBuf::from(std::env::var_os("MONDRIAN_ALSA_RESTART_DIR").unwrap());
        let ready = lab.join("stereo-ready");
        assert!(!ready.exists());
        let selection = RealtimeAudioOutputDeviceSelection::SystemDefault;
        let rate = 48_000;
        let surround = AudioChannelLayout::Surround51Side;
        let (output, mut handle, old) =
            RealtimeAudioOutput::try_new(&selection, rate, surround).unwrap();
        let mut pcm = AudioBuffer::silent(rate, surround, rate as usize);
        pcm.samples.fill(0.0625);
        play_input(&mut handle, &pcm);
        // The harness terminates only its private server after playback starts.
        std::fs::write(lab.join("stream-active"), []).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !old.snapshot().stream_failed {
            assert!(Instant::now() < deadline, "device loss was not reported");
            thread::sleep(Duration::from_millis(5));
        }
        drop(handle);
        drop(output);
        let retired = old.snapshot();
        std::fs::write(lab.join("stream-retired"), []).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "stereo endpoint did not appear");
            thread::sleep(Duration::from_millis(10));
        }

        let stereo = AudioChannelLayout::Stereo;
        let (replacement, mut handle, new) =
            RealtimeAudioOutput::try_new(&selection, rate, stereo).unwrap();
        let mut pcm = AudioBuffer::silent(rate, stereo, rate as usize);
        for pair in pcm.samples.chunks_exact_mut(2) {
            pair.copy_from_slice(&[0.125, -0.125]);
        }
        play_input(&mut handle, &pcm);
        let live = new.snapshot();
        assert_eq!(live.contract.channel_layout, stereo);
        assert_ne!(live.stream_generation, retired.stream_generation);
        thread::sleep(Duration::from_millis(200));
        let later = new.snapshot();
        assert!(!later.stream_failed);
        assert!(later.active_callback_consumed_frames > live.active_callback_consumed_frames);
        assert_eq!(later.underrun_frames(), 0);
        assert!(old.snapshot().stream_failed);
        assert_eq!(old.snapshot().callback_count, retired.callback_count);
        drop(replacement);
    }

    #[test]
    #[ignore = "requires a private ALSA capture PCM with a controlled channel map"]
    fn named_alsa_output_uses_the_open_stream_speaker_order() {
        let case = std::env::var("MONDRIAN_ALSA_SPEAKER_PROBE").unwrap();
        let capture = PathBuf::from(std::env::var_os("MONDRIAN_ALSA_CAPTURE").unwrap());
        let sample_rate = 48_000;
        let paced = case.starts_with("pipewire-");
        let layout = match case.as_str() {
            "pipewire-7.1" => AudioChannelLayout::Surround71,
            "pipewire-5.1-back" => AudioChannelLayout::Surround51Back,
            _ => AudioChannelLayout::Surround51Side,
        };
        let selection = RealtimeAudioOutputDeviceSelection::SystemDefault;
        let created = RealtimeAudioOutput::try_new(&selection, sample_rate, layout);
        if matches!(
            case.as_str(),
            "duplicate" | "missing" | "flagged" | "fixed-back"
        ) {
            let error = created.err().expect("invalid device map must refuse before playback");
            assert_eq!(
                error.into_open_failure(sample_rate, layout).code,
                ChannelSemanticsUnproven,
            );
            assert!(std::fs::read(capture).map_or(true, |bytes| bytes.is_empty()));
            return;
        }
        let (output, mut handle, observer) = created.unwrap();
        let evidence = &output.device_evidence;
        assert_eq!(evidence.contract.channel_layout, layout);
        assert_eq!(
            evidence.contract.channel_semantics,
            RealtimeAudioChannelSemantics::LinuxAlsaSpeakerMap
        );
        assert_eq!(
            evidence.contract.sample_format,
            RealtimeAudioSampleFormat::F32
        );
        let mut input = AudioBuffer::silent(
            sample_rate,
            layout,
            evidence.buffer_frames.unwrap() as usize,
        );
        let impulse: Vec<_> = (1..=usize::from(evidence.contract.channels()))
            .map(|index| index as f32 / 16.0)
            .collect();
        input.samples[..impulse.len()].copy_from_slice(&impulse);
        play_input(&mut handle, &input);
        if paced {
            let first = observer.snapshot();
            let interval = Duration::from_millis(200);
            thread::sleep(interval);
            let last = observer.snapshot();
            assert!(!last.stream_failed);
            let frames =
                last.active_callback_consumed_frames - first.active_callback_consumed_frames;
            let media_time = Duration::from_secs_f64(frames as f64 / f64::from(sample_rate));
            let wall_time = last.captured_at - first.captured_at;
            // A real graph advances with wall time, with at most a buffer's lead
            // or lag between snapshots at arbitrary phases of the device clock.
            let bound =
                Duration::from_secs_f64(input.frame_count() as f64 / f64::from(sample_rate));
            assert!(
                media_time.abs_diff(wall_time) <= bound,
                "{media_time:?} vs {wall_time:?}"
            );
        }
        drop(output);
        let bytes = std::fs::read(capture).unwrap();
        let expected = match case.as_str() {
            "ordered" => impulse,
            "pipewire-5.1-side" | "pipewire-5.1-back" => vec![
                impulse[0], impulse[1], impulse[4], impulse[5], impulse[2], impulse[3],
            ],
            "permuted" => vec![
                impulse[1], impulse[0], impulse[3], impulse[2], impulse[5], impulse[4],
            ],
            "pipewire-7.1" => vec![
                impulse[0], impulse[1], impulse[4], impulse[5], impulse[2], impulse[3], impulse[6],
                impulse[7],
            ],
            _ => panic!("unknown capture case"),
        };
        let frame_bytes = expected.len() * size_of::<f32>();
        assert!(bytes.len().is_multiple_of(frame_bytes));
        let signals: Vec<_> = bytes
            .chunks_exact(frame_bytes)
            .filter_map(|frame| {
                let samples: Vec<_> = frame
                    .chunks_exact(size_of::<f32>())
                    .map(|sample| f32::from_ne_bytes(sample.try_into().unwrap()))
                    .collect();
                samples.iter().any(|&value| value != 0.0).then_some(samples)
            })
            .collect();
        assert_eq!(signals, [expected]);
    }
}

//! Pure geometry and bounded construction for the known audio-buffer family.
//! This is not a grant ledger, authority, full SDK heap or plugin allocation bound.
use super::{
    AudioBusBuffer, AudioBusConfig, AudioLevels, BusAudioBuffers, ChannelLevel, SpeakerArrangement,
};
use crate::error::{Error, ProcessingResourceError as Refusal, Result};
use crate::internal::automation_input::AutomationBounds;
use crate::internal::automation_output::OutputBounds;
use std::alloc::Layout;

/// Immutable opt-in limits, installed before native default activation and setup.
/// The byte quote covers two ProcessData generations, audio activation overlap,
/// owned/raw arrangements, one caller buffer set, two layouts and meter channels.
/// Optional automation requests cover prepared input and output COM views
/// and their point storage. Other COM payloads, metadata text, native allocations and
/// allocator bookkeeping are outside this family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessingResourceBounds {
    max_audio_buses_per_direction: usize,
    max_channels_per_bus: usize,
    max_total_declared_channels: usize,
    max_block_frames: usize,
    pub(crate) automation: Option<AutomationBounds>,
    pub(crate) automation_output: Option<OutputBounds>,
}
fn refused(reason: Refusal) -> Error {
    Error::ProcessingResources(reason)
}
pub(crate) fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or_else(|| refused(Refusal::ExtentOverflow))
}
pub(crate) fn mul(a: usize, b: usize) -> Result<usize> {
    a.checked_mul(b)
        .ok_or_else(|| refused(Refusal::ExtentOverflow))
}
pub(crate) fn array<T>(count: usize) -> Result<usize> {
    Layout::array::<T>(count)
        .map(|v| v.size())
        .map_err(|_| refused(Refusal::ExtentOverflow))
}
impl ProcessingResourceBounds {
    /// Validate explicit geometry and its complete checked family byte quote.
    /// Zero buses/channels are allowed; a process block is positive and i32-sized.
    pub fn new(
        max_audio_buses_per_direction: usize,
        max_channels_per_bus: usize,
        max_total_declared_channels: usize,
        max_block_frames: usize,
    ) -> Result<Self> {
        if max_audio_buses_per_direction > i32::MAX as usize
            || max_channels_per_bus > i32::MAX as usize
            || max_block_frames == 0
            || max_block_frames > i32::MAX as usize
        {
            return Err(refused(Refusal::InvalidGeometry));
        }
        let value = Self {
            max_audio_buses_per_direction,
            max_channels_per_bus,
            max_total_declared_channels,
            max_block_frames,
            automation: None,
            automation_output: None,
        };
        value.host_buffer_peak_bytes()?;
        Ok(value)
    }

    /// Use the admitted processor event budget and installed parameter count
    /// to prepare the native input queues before entering the signal path.
    pub fn with_parameter_input(mut self, lanes: usize, events: usize) -> Result<Self> {
        self.automation = (lanes != 0 && events != 0)
            .then(|| AutomationBounds::new(lanes, events))
            .transpose()?;
        self.host_buffer_peak_bytes()?;
        Ok(self)
    }
    /// Prepare a bounded native output arena even for a plugin declaring zero
    /// parameters. Both lane and point capacities are fixed before processing.
    pub fn with_parameter_output(mut self, lanes: usize, points: usize) -> Result<Self> {
        self.automation_output = Some(OutputBounds::new(lanes, points, self.max_block_frames)?);
        self.host_buffer_peak_bytes()?;
        Ok(self)
    }
    /// Conservative allocator-requested byte upper bound U=2P+2A+Q+W+2L+M.
    /// P uses f64, W uses f32 including inactive samples, and M includes stereo
    /// fallback. This is one consumer's W, not arbitrary caller allocations.
    pub fn host_buffer_peak_bytes(self) -> Result<usize> {
        let buses = mul(2, self.max_audio_buses_per_direction)?;
        let channels = self
            .max_total_declared_channels
            .min(mul(buses, self.max_channels_per_bus)?);
        let samples = mul(channels, self.max_block_frames)?;
        let p = add(
            crate::internal::plugin_impl::host_process_data_layout().size(),
            native_audio_bytes::<f64>(buses, channels, channels, samples)?,
        )?;
        let a = array::<bool>(buses)?;
        let q = mul(2, array::<u64>(buses)?)?;
        let w = caller_audio_bytes(buses, channels, samples)?;
        let l = array::<AudioBusConfig>(buses)?;
        let m = array::<ChannelLevel>(self.max_total_declared_channels.max(2))?;
        let audio = add(
            mul(2, p)?,
            add(mul(2, a)?, add(q, add(w, add(mul(2, l)?, m)?)?)?)?,
        )?;
        let audio_and_input = match self.automation {
            Some(bounds) => add(
                add(audio, mul(2, bounds.bytes()?)?)?,
                crate::internal::plugin_impl::parameter_staging_growth_bytes(bounds.events)?,
            ),
            None => Ok(audio),
        }?;
        match self.automation_output {
            Some(bounds) => add(audio_and_input, mul(2, bounds.bytes()?)?),
            None => Ok(audio_and_input),
        }
    }
    /// Additional storage while replacing a retained SDK and caller audio buffer set.
    ///
    /// Covers both new sets at their declared geometry, using f64 for the native
    /// bound and including inactive channels. The original sets must remain
    /// accounted for separately until replacement succeeds.
    pub fn stopped_audio_replacement_bytes(
        self,
        inputs: &[SpeakerArrangement],
        outputs: &[SpeakerArrangement],
        frames: usize,
    ) -> Result<usize> {
        self.frames(frames)?;
        self.buses(inputs.len())?;
        self.buses(outputs.len())?;
        let buses = add(inputs.len(), outputs.len())?;
        let mut channels = 0;
        for row in inputs.iter().chain(outputs) {
            let width = row.channel_count();
            if width == 0 {
                return Err(refused(Refusal::InvalidGeometry));
            }
            self.channels(width)?;
            channels = add(channels, width)?;
            self.total(channels)?;
        }
        let samples = mul(channels, frames)?;
        add(
            native_audio_bytes::<f64>(buses, channels, channels, samples)?,
            caller_audio_bytes(buses, channels, samples)?,
        )
    }
    pub(crate) fn replaced_audio_bytes<T>(
        inputs: &[AudioBusConfig],
        outputs: &[AudioBusConfig],
        frames: usize,
    ) -> Result<usize> {
        let buses = add(inputs.len(), outputs.len())?;
        let mut declared = 0;
        let mut active = 0;
        for bus in inputs.iter().chain(outputs) {
            declared = add(declared, bus.channel_count)?;
            if bus.active {
                active = add(active, bus.channel_count)?;
            }
        }
        add(
            native_audio_bytes::<T>(buses, declared, active, mul(active, frames)?)?,
            caller_audio_bytes(buses, declared, mul(declared, frames)?)?,
        )
    }
    pub(crate) fn meter_capacity(self) -> usize {
        self.max_total_declared_channels.max(2)
    }
    pub(crate) fn buses(self, actual: usize) -> Result<()> {
        if actual > self.max_audio_buses_per_direction {
            Err(refused(Refusal::BusCount))
        } else {
            Ok(())
        }
    }
    pub(crate) fn native_buses(self, actual: i32) -> Result<usize> {
        let actual = usize::try_from(actual).map_err(|_| refused(Refusal::BusCount))?;
        self.buses(actual)?;
        Ok(actual)
    }
    pub(crate) fn channels(self, actual: usize) -> Result<()> {
        if actual > self.max_channels_per_bus {
            Err(refused(Refusal::ChannelCount))
        } else {
            Ok(())
        }
    }
    pub(crate) fn total(self, actual: usize) -> Result<()> {
        if actual > self.max_total_declared_channels {
            Err(refused(Refusal::TotalChannels))
        } else {
            Ok(())
        }
    }
    pub(crate) fn frames(self, actual: usize) -> Result<()> {
        if actual == 0 || actual > self.max_block_frames {
            Err(refused(Refusal::BlockFrames))
        } else {
            Ok(())
        }
    }
    fn bus_layout(self, inputs: &[AudioBusConfig], outputs: &[AudioBusConfig]) -> Result<()> {
        self.buses(inputs.len())?;
        self.buses(outputs.len())?;
        let mut total = 0;
        for bus in inputs.iter().chain(outputs) {
            self.channels(bus.channel_count)?;
            total = add(total, bus.channel_count)?;
            self.total(total)?;
        }
        Ok(())
    }
}
fn native_audio_bytes<T>(
    buses: usize,
    declared: usize,
    active: usize,
    samples: usize,
) -> Result<usize> {
    use vst3::Steinberg::Vst::AudioBusBuffers;
    add(
        array::<AudioBusBuffers>(buses)?,
        add(
            array::<Vec<T>>(active)?,
            add(
                array::<T>(samples)?,
                add(array::<Vec<*mut T>>(buses)?, array::<*mut T>(declared)?)?,
            )?,
        )?,
    )
}

fn caller_audio_bytes(buses: usize, channels: usize, samples: usize) -> Result<usize> {
    add(
        array::<AudioBusBuffer>(buses)?,
        add(array::<Vec<f32>>(channels)?, array::<f32>(samples)?)?,
    )
}

pub(crate) fn vector<T>(count: usize) -> Result<Vec<T>> {
    Layout::array::<T>(count).map_err(|_| refused(Refusal::ExtentOverflow))?;
    let mut value = Vec::new();
    value
        .try_reserve_exact(count)
        .map_err(|_| refused(Refusal::AllocationFailed))?;
    if std::mem::size_of::<T>() != 0 && value.capacity() > count {
        return Err(refused(Refusal::AllocationExtent));
    }
    Ok(value)
}
pub(crate) fn samples<T: Default>(channels: usize, frames: usize) -> Result<Vec<Vec<T>>> {
    let mut result = vector(channels)?;
    for _ in 0..channels {
        let mut samples = vector(frames)?;
        for _ in 0..frames {
            samples.push(T::default());
        }
        result.push(samples);
    }
    Ok(result)
}
pub(crate) fn caller_buffers(
    bounds: ProcessingResourceBounds,
    inputs: &[AudioBusConfig],
    outputs: &[AudioBusConfig],
    frames: usize,
    rate: f64,
) -> Result<BusAudioBuffers> {
    bounds.frames(frames)?;
    bounds.bus_layout(inputs, outputs)?;
    let side = |buses: &[AudioBusConfig]| -> Result<Vec<AudioBusBuffer>> {
        let mut result = vector(buses.len())?;
        for bus in buses {
            result.push(AudioBusBuffer {
                active: bus.active,
                channels: samples(bus.channel_count, frames)?,
            });
        }
        Ok(result)
    };
    Ok(BusAudioBuffers {
        inputs: side(inputs)?,
        outputs: side(outputs)?,
        sample_rate: rate,
        block_size: frames,
    })
}
pub(crate) fn reserved_levels(bounds: ProcessingResourceBounds) -> Result<AudioLevels> {
    Ok(AudioLevels {
        channels: vector(bounds.meter_capacity())?,
    })
}

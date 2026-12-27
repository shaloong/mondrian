//! Callback and PCM oracle for CLAP processing suspension.
use super::Shared;
use clack_extensions::log::{HostLog, LogSeverity};
use clack_extensions::tail::{HostTail, TailLength};
use clack_plugin::prelude::*;
use std::sync::atomic::Ordering;

pub(super) const MODE: u8 = 26;
pub(super) const QUIET_MODE: u8 = 27;
pub(super) const TAIL_MODE: u8 = 28;
pub(super) const DYNAMIC_TAIL_MODE: u8 = 29;
pub(super) const TAIL_FRAMES: u32 = 4;

pub(super) fn renders_auxiliary(mode: u8) -> bool {
    matches!(mode, QUIET_MODE | TAIL_MODE)
}

pub(super) fn service_main_wake(shared: &Shared<'_>) {
    if shared.sleep_main_wake_pending.swap(false, Ordering::AcqRel) {
        shared.host.request_process();
        if let Some(logger) = shared.host.get_extension::<HostLog>() {
            logger.log(
                &shared.host,
                LogSeverity::Info,
                c"sleep:requested-process-on-main",
            );
        }
    }
}

#[derive(Default)]
pub(super) struct SleepProbe {
    starts: u16,
    processing: bool,
    invalid_stop: bool,
    mode: u8,
    tail_remaining: usize,
    last_input: [f32; 2],
    tail: u32,
}

impl SleepProbe {
    pub(super) fn new(mode: u8) -> Option<Self> {
        matches!(mode, MODE | QUIET_MODE | TAIL_MODE | DYNAMIC_TAIL_MODE)
            .then(|| Self { mode, ..Self::default() })
    }

    pub(super) fn reset(&mut self) {
        self.tail_remaining = 0;
        self.last_input = [0.0; 2];
    }

    pub(super) fn declared_tail(&self) -> Option<TailLength> {
        match self.mode {
            TAIL_MODE => Some(TailLength::Finite(TAIL_FRAMES)),
            DYNAMIC_TAIL_MODE => Some(TailLength::Finite(self.tail)),
            _ => None,
        }
    }

    pub(super) fn start(&mut self) -> Result<(), PluginError> {
        if self.processing || self.invalid_stop {
            return Err(PluginError::Message("unbalanced native Start/Stop"));
        }
        self.starts += 1;
        self.processing = true;
        Ok(())
    }

    pub(super) fn stop(&mut self, shared: &Shared<'_>) {
        self.invalid_stop |= !self.processing;
        self.processing = false;
        if self.mode != MODE {
            return;
        }
        if self.starts == 2 {
            shared.host.request_process();
        }
        if self.starts == 5 {
            // Process has returned Sleep after the fifth Start. The main role
            // makes its own request between DSP calls.
            shared.sleep_main_wake_pending.store(true, Ordering::Release);
            shared.host.request_callback();
        }
    }

    pub(super) fn process(
        &mut self,
        mut audio: Audio<'_>,
        mix: &mut [[f32; 2]],
        host: &mut HostAudioProcessorHandle<'_>,
    ) -> Result<ProcessStatus, PluginError> {
        if !self.processing || self.invalid_stop || audio.input_port_count() != 3 {
            return Err(PluginError::Message(
                "sleep probe lacks its original active ports",
            ));
        }
        let mix = mix
            .get_mut(..audio.frames_count() as usize)
            .ok_or(PluginError::Message("sleep probe block extent"))?;
        let baseline = if self.mode == MODE {
            f32::from(self.starts) / 32.0
        } else {
            0.0
        };
        mix.fill([baseline; 2]);
        let mut silent = true;
        for (index, port) in audio.input_ports().enumerate() {
            let channels = port.channels()?.into_f32().ok_or(PluginError::Message("input f32"))?;
            for (channel, samples) in channels.iter().enumerate() {
                for (frame, &sample) in mix.iter_mut().zip(samples) {
                    if index == 2 && sample != 0.0 {
                        return Err(PluginError::Message("unrouted input is not silent"));
                    }
                    silent &= sample == 0.0;
                    frame[channel] += sample * (index + 1) as f32;
                }
            }
        }
        if self.mode == DYNAMIC_TAIL_MODE {
            return self.process_dynamic_tail(audio, mix, host);
        }
        let mut output = audio.output_port(0).ok_or(PluginError::Message("main output"))?;
        let mut output = output.channels()?.into_f32().ok_or(PluginError::Message("output f32"))?;
        for (channel, samples) in output.iter_mut().enumerate() {
            for (out, frame) in samples.iter_mut().zip(mix.iter()) {
                *out = if renders_auxiliary(self.mode) {
                    0.0
                } else {
                    frame[channel]
                };
            }
        }
        if renders_auxiliary(self.mode) {
            return self.process_auxiliary_tail(audio, mix);
        }
        if silent {
            if self.starts == 1 {
                host.request_process();
            }
            Ok(ProcessStatus::Sleep)
        } else {
            Ok(ProcessStatus::Continue)
        }
    }

    fn process_auxiliary_tail(
        &mut self,
        mut audio: Audio<'_>,
        mix: &[[f32; 2]],
    ) -> Result<ProcessStatus, PluginError> {
        let mut output = audio.output_port(1).ok_or(PluginError::Message("auxiliary output"))?;
        let channels = output.channels()?.into_f32().ok_or(PluginError::Message("output f32"))?;
        let mut channels = channels.into_iter();
        let left = channels.next().ok_or(PluginError::Message("auxiliary left"))?;
        let right = channels.next().ok_or(PluginError::Message("auxiliary right"))?;
        left.fill(0.0);
        for (sample, input) in right.iter_mut().zip(mix) {
            if *input != [0.0; 2] {
                self.tail_remaining =
                    1 + TAIL_FRAMES as usize - usize::from(self.mode == QUIET_MODE);
            }
            *sample = if self.tail_remaining == 0 {
                0.0
            } else {
                self.tail_remaining -= 1;
                if self.mode == TAIL_MODE && self.tail_remaining != 0 {
                    0.0
                } else {
                    f32::from(self.starts) / 268_435_456.0
                }
            };
        }
        Ok(if self.mode == TAIL_MODE {
            ProcessStatus::Tail
        } else {
            ProcessStatus::ContinueIfNotQuiet
        })
    }

    fn process_dynamic_tail(
        &mut self,
        mut audio: Audio<'_>,
        mix: &[[f32; 2]],
        host: &mut HostAudioProcessorHandle<'_>,
    ) -> Result<ProcessStatus, PluginError> {
        let mut output = audio.output_port(0).ok_or(PluginError::Message("main output"))?;
        let mut channels = output
            .channels()?
            .into_f32()
            .ok_or(PluginError::Message("output f32"))?
            .into_iter();
        let left = channels.next().ok_or(PluginError::Message("main left"))?;
        let right = channels.next().ok_or(PluginError::Message("main right"))?;
        for ((left, right), input) in left.iter_mut().zip(right).zip(mix) {
            let frame = if *input != [0.0; 2] {
                self.last_input = *input;
                let next = if input[0] >= 1.0 { TAIL_FRAMES } else { 2 };
                if self.tail != next {
                    self.tail = next;
                    let extension = host
                        .get_extension::<HostTail>()
                        .ok_or(PluginError::Message("host tail extension"))?;
                    extension.changed(host);
                }
                self.tail_remaining = self.tail as usize;
                [0.0; 2]
            } else if self.tail_remaining == 0 {
                [0.0; 2]
            } else {
                self.tail_remaining -= 1;
                if self.tail_remaining == 0 {
                    self.last_input
                } else {
                    [0.0; 2]
                }
            };
            *left = frame[0];
            *right = frame[1];
        }
        Ok(ProcessStatus::Tail)
    }
}

//! Bounded event staging in the existing exclusive Audio Session.

use super::*;
use crate::schedule::PreparedGeneratedNoteRoute;
use crate::{AudioGeneratedEvent, AudioResourceFootprintError, AUDIO_GENERATED_NOTES_PER_BLOCK};

#[derive(Clone, Copy)]
pub(super) struct QueuedNote {
    pub(super) route: usize,
    pub(super) event: AudioGeneratedEvent,
    pub(super) due: i64,
    target: usize,
    order: u64,
}

pub(super) struct GeneratedNoteCapture {
    events: Vec<AudioGeneratedEvent>,
    refused: bool,
}

impl GeneratedNoteCapture {
    pub(super) fn capture(
        &mut self,
        frames: usize,
        notes: &mut dyn ExactSizeIterator<Item = AudioGeneratedEvent>,
    ) -> bool {
        if self.refused || notes.len() > self.events.capacity() - self.events.len() {
            self.refused = true;
            return false;
        }
        let before = self.events.len();
        // Bounds are checked on every push even when a custom iterator violates
        // its declared length. No allocation is permitted in the process call.
        for event in notes {
            if !event.valid(frames) || self.events.len() == self.events.capacity() {
                self.events.truncate(before);
                self.refused = true;
                return false;
            }
            self.events.push(event);
        }
        true
    }

    pub(super) fn clear(&mut self) {
        self.events.clear();
        self.refused = false;
    }
}

pub(super) struct GeneratedNoteRouting {
    pending: Vec<QueuedNote>,
    next_order: u64,
    pub(super) capture: GeneratedNoteCapture,
}

impl GeneratedNoteRouting {
    fn capacity(routes: usize) -> Result<usize, AudioResourceFootprintError> {
        routes
            .checked_mul(AUDIO_GENERATED_NOTES_PER_BLOCK)
            .ok_or(AudioResourceFootprintError::ExtentOverflow)
    }

    pub(super) fn storage_bytes(routes: usize) -> Result<usize, AudioResourceFootprintError> {
        if routes == 0 {
            return Ok(0);
        }
        let overflow = |_| AudioResourceFootprintError::ExtentOverflow;
        let pending = std::alloc::Layout::array::<QueuedNote>(Self::capacity(routes)?)
            .map_err(overflow)?
            .size();
        let capture =
            std::alloc::Layout::array::<AudioGeneratedEvent>(AUDIO_GENERATED_NOTES_PER_BLOCK)
                .map_err(overflow)?
                .size();
        pending.checked_add(capture).ok_or(AudioResourceFootprintError::ExtentOverflow)
    }

    pub(super) fn allocate(routes: usize) -> Result<Option<Self>, AudioExecutionError> {
        if routes == 0 {
            return Ok(None);
        }
        fn reserve<T>(count: usize) -> Result<Vec<T>, AudioExecutionError> {
            let mut storage = Vec::new();
            storage
                .try_reserve_exact(count)
                .map_err(|_| AudioExecutionError::BufferTooLarge)?;
            if storage.capacity() != count {
                return Err(AudioExecutionError::InvalidPreparedSchedule);
            }
            Ok(storage)
        }
        let capacity = Self::capacity(routes).map_err(|_| AudioExecutionError::BufferTooLarge)?;
        Ok(Some(Self {
            pending: reserve(capacity)?,
            next_order: 0,
            capture: GeneratedNoteCapture {
                events: reserve(AUDIO_GENERATED_NOTES_PER_BLOCK)?,
                refused: false,
            },
        }))
    }

    pub(super) fn reset(&mut self) {
        self.pending.clear();
        self.capture.clear();
        self.next_order = 0;
    }

    pub(super) fn publish(
        &mut self,
        routes: &[PreparedGeneratedNoteRoute],
        producer: usize,
        execution_start: i64,
    ) -> Result<(), AudioProcessorHostError> {
        if self.capture.refused {
            return Err(notes::refusal("generated Note capture refused"));
        }
        let deliveries = || {
            self.capture.events.iter().copied().flat_map(|event| {
                routes
                    .iter()
                    .enumerate()
                    .filter(move |(_, route)| {
                        route.source_processor == producer
                            && route.source_port == event.port_index()
                    })
                    .map(move |(index, route)| (event, index, route))
            })
        };
        let due = |event: AudioGeneratedEvent, route: &PreparedGeneratedNoteRoute| {
            i64::try_from(route.delay_frames)
                .ok()
                .and_then(|delay| {
                    execution_start
                        .checked_add(i64::from(event.sample_offset()))?
                        .checked_add(delay)
                })
                .ok_or_else(|| notes::refusal("generated Note time overflow"))
        };
        let mut count = 0;
        let mut order = self.next_order;
        for (event, _, route) in deliveries() {
            due(event, route)?;
            if count == self.pending.capacity() - self.pending.len() {
                return Err(notes::refusal("generated Note pending capacity"));
            }
            count += 1;
            order = order
                .checked_add(1)
                .ok_or_else(|| notes::refusal("generated Note order exhausted"))?;
        }
        for (event, index, route) in deliveries() {
            self.pending.push(QueuedNote {
                route: index,
                event,
                due: due(event, route).expect("preflight proved event time"),
                target: route.target_processor,
                order: self.next_order,
            });
            self.next_order += 1;
        }
        debug_assert_eq!(self.next_order, order);
        if count != 0 {
            self.pending
                .sort_unstable_by_key(|event| (event.target, event.due, event.order));
        }
        Ok(())
    }

    pub(super) fn ready(
        &self,
        target: usize,
        execution_start: i64,
        frames: usize,
    ) -> Result<std::ops::Range<usize>, AudioProcessorHostError> {
        let execution_end = i64::try_from(frames)
            .ok()
            .and_then(|frames| execution_start.checked_add(frames))
            .ok_or_else(|| notes::refusal("generated Note input window overflow"))?;
        let start = self.pending.partition_point(|event| event.target < target);
        let end = self
            .pending
            .partition_point(|event| (event.target, event.due) < (target, execution_end));
        if start != end && self.pending[start].due < execution_start {
            return Err(notes::refusal("generated Note missed its input window"));
        }
        Ok(start..end)
    }

    pub(super) fn queued(&self, range: std::ops::Range<usize>) -> &[QueuedNote] {
        &self.pending[range]
    }

    pub(super) fn consume(&mut self, range: std::ops::Range<usize>) {
        self.pending.drain(range);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioChannelEvent, AudioChannelPayload, AudioGeneratedNote, AudioMidiValue};

    fn note() -> AudioGeneratedNote {
        AudioGeneratedNote {
            ump_group: 0,
            sample_offset: 3,
            payload: crate::AudioGeneratedNotePayload::On(0.75),
            port_index: 5,
            channel: 3,
            key: 60,
            native_note_id: -1,
        }
    }

    #[test]
    fn staged_batch_lands_in_next_half_open_window_and_reset_clears_it() {
        let mut routing = GeneratedNoteRouting::allocate(2).unwrap().unwrap();
        let routes = [
            PreparedGeneratedNoteRoute {
                source_processor: 0,
                target_processor: 1,
                source_port: 5,
                target_port: 0,
                delay_frames: 0,
            },
            PreparedGeneratedNoteRoute {
                source_processor: 0,
                target_processor: 2,
                source_port: 5,
                target_port: 0,
                delay_frames: 5,
            },
        ];
        let first = note();
        let second = AudioGeneratedNote {
            payload: crate::AudioGeneratedNotePayload::Off(0.75),
            ..first
        };
        let control = AudioGeneratedEvent::Channel(AudioChannelEvent {
            sample_offset: first.sample_offset,
            port_index: first.port_index,
            ump_group: first.ump_group,
            channel: first.channel,
            payload: AudioChannelPayload::ControlChange {
                controller: 1,
                value: AudioMidiValue::Bits7(64),
            },
        });
        assert!(routing
            .capture
            .capture(8, &mut [control, first.into(), second.into()].into_iter()));
        routing.publish(&routes, 0, 100).unwrap();
        let ready = routing.ready(1, 100, 8).unwrap();
        assert_eq!(
            routing
                .queued(ready.clone())
                .iter()
                .map(|event| (event.due, event.event))
                .collect::<Vec<_>>(),
            [(103, control), (103, first.into()), (103, second.into())]
        );
        routing.consume(ready);
        assert!(routing.ready(2, 100, 8).unwrap().is_empty());
        let due = routing.ready(2, 108, 1).unwrap();
        assert_eq!(
            routing
                .queued(due)
                .iter()
                .map(|event| (event.due, event.event))
                .collect::<Vec<_>>(),
            [(108, control), (108, first.into()), (108, second.into())]
        );
        assert!(routing.ready(2, 109, 1).is_err());
        routing.reset();
        assert!(routing.ready(2, 108, 1).unwrap().is_empty());
    }

    #[test]
    fn invalid_capture_or_timing_leaves_the_pending_queue_untouched() {
        let mut routing = GeneratedNoteRouting::allocate(1).unwrap().unwrap();
        let first = note();
        let outside = AudioGeneratedNote { sample_offset: 8, ..first };
        assert!(!routing.capture.capture(8, &mut [first.into(), outside.into()].into_iter()));
        assert!(routing.capture.events.is_empty());
        assert!(routing.publish(&[], 0, 0).is_err());
        routing.capture.clear();
        assert!(routing.capture.capture(8, &mut [first.into()].into_iter()));
        let routes = [PreparedGeneratedNoteRoute {
            source_processor: 0,
            target_processor: 1,
            source_port: 5,
            target_port: 0,
            delay_frames: 5,
        }];
        assert!(routing.publish(&routes, 0, i64::MAX - 4).is_err());
        assert!(routing.pending.is_empty());
    }
}

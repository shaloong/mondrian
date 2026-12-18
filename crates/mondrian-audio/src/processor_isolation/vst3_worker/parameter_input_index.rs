//! Prepared descriptor positions and bounded indices into the original block.
//! This stores no parameter values or independent automation authority.

use super::*;
use crate::processor_isolation::protocol::SharedParameterEvent;

#[derive(Clone, Copy, Default)]
struct Lane {
    descriptor: usize,
    start: usize,
    count: usize,
    written: usize,
}

pub(super) struct ParameterInputIndex {
    lanes: Vec<Lane>,
    events: Vec<usize>,
    // Sorted writable native IDs and the optional canonical lane for each.
    // These are addressing metadata, never cached parameter values.
    mapped_lanes: Vec<(u32, Option<usize>)>,
}

impl ParameterInputIndex {
    #[cfg(test)]
    pub(super) fn new(payload: &Vst3Payload) -> Result<Self, AudioProcessorHostError> {
        Self::with_capacity(payload, MAX_EVENTS_PER_BLOCK, false)
    }

    pub(super) fn with_capacity(
        payload: &Vst3Payload,
        points: usize,
        channel_mapping: bool,
    ) -> Result<Self, AudioProcessorHostError> {
        if payload.parameter_ids.len() > MAX_PARAMETERS {
            return Err(invalid(
                "VST3 parameter index exceeds the admitted lane bound",
            ));
        }
        let mut lanes = Vec::with_capacity(payload.parameter_ids.len());
        for id in &payload.parameter_ids {
            let descriptor = payload
                .parameters
                .iter()
                .position(|parameter| parameter.id == *id && !parameter.read_only)
                .ok_or_else(|| invalid("VST3 parameter index has no writable descriptor"))?;
            lanes.push(Lane { descriptor, ..Lane::default() });
        }
        let capacity = Self::event_capacity(lanes.len(), points);
        let mut events = Vec::new();
        events
            .try_reserve_exact(capacity)
            .map_err(|_| unavailable("VST3 parameter index allocation failed"))?;
        events.resize(capacity, 0);
        let mut mapped_lanes = Vec::new();
        if channel_mapping {
            let count = payload.parameters.iter().filter(|parameter| !parameter.read_only).count();
            mapped_lanes
                .try_reserve_exact(count)
                .map_err(|_| unavailable("VST3 mapped parameter index allocation failed"))?;
            mapped_lanes.extend(
                payload
                    .parameters
                    .iter()
                    .filter(|parameter| !parameter.read_only)
                    .map(|parameter| (parameter.id, None)),
            );
            mapped_lanes.sort_unstable_by_key(|&(id, _)| id);
            for (lane, &id) in payload.parameter_ids.iter().enumerate() {
                let index =
                    mapped_lanes.binary_search_by_key(&id, |&(id, _)| id).map_err(|_| {
                        invalid("VST3 mapped parameter lane has no writable descriptor")
                    })?;
                mapped_lanes[index].1 = Some(lane);
            }
        }
        Ok(Self { lanes, events, mapped_lanes })
    }

    fn event_capacity(lanes: usize, capacity: usize) -> usize {
        if lanes == 0 {
            0
        } else {
            capacity
        }
    }

    pub(super) fn prepared_storage_layout(
        lanes: usize,
        capacity: usize,
        channel_mapping: bool,
    ) -> Result<crate::NativeHostBufferLayout, AudioProcessorHostError> {
        Self::storage_layout(
            lanes,
            Self::event_capacity(lanes, capacity),
            lanes,
            if channel_mapping { lanes } else { 0 },
        )
    }

    pub(super) fn observed_storage_layout(
        &self,
        values_capacity: usize,
    ) -> Result<crate::NativeHostBufferLayout, AudioProcessorHostError> {
        Self::storage_layout(
            self.lanes.capacity(),
            self.events.capacity(),
            values_capacity,
            self.mapped_lanes.capacity(),
        )
    }

    fn storage_layout(
        lanes: usize,
        events: usize,
        values: usize,
        mapped_lanes: usize,
    ) -> Result<crate::NativeHostBufferLayout, AudioProcessorHostError> {
        let lane = std::alloc::Layout::array::<Lane>(lanes)
            .map_err(|_| invalid("VST3 parameter lane storage overflowed"))?;
        let event = std::alloc::Layout::array::<usize>(events)
            .map_err(|_| invalid("VST3 parameter index storage overflowed"))?;
        let value = std::alloc::Layout::array::<Option<f64>>(values)
            .map_err(|_| invalid("VST3 parameter evidence storage overflowed"))?;
        let mapping = std::alloc::Layout::array::<(u32, Option<usize>)>(mapped_lanes)
            .map_err(|_| invalid("VST3 mapped parameter addressing storage overflowed"))?;
        let bytes = lane
            .size()
            .checked_add(event.size())
            .and_then(|bytes| bytes.checked_add(value.size()))
            .and_then(|bytes| bytes.checked_add(mapping.size()))
            .ok_or_else(|| invalid("VST3 parameter backing sum overflowed"))?;
        // Sum of distinct Vec backings, independent of allocator bookkeeping.
        Ok(crate::NativeHostBufferLayout {
            bytes,
            alignment: lane.align().max(event.align()).max(value.align()).max(mapping.align()),
        })
    }

    pub(super) fn lane_count(&self) -> usize {
        self.lanes.len()
    }

    pub(super) fn descriptor(&self, lane: usize) -> usize {
        self.lanes[lane].descriptor
    }

    pub(super) fn prepare(
        &mut self,
        events: &[SharedParameterEvent],
    ) -> Result<(), AudioProcessorHostError> {
        if events.len() > self.events.len() {
            return Err(AudioProcessorHostError::Process(
                "VST3 parameter event capacity exceeded".to_owned(),
            ));
        }
        for lane in &mut self.lanes {
            lane.count = 0;
            lane.written = 0;
        }
        for event in events {
            // Canonical Worker admission already refuses out-of-range lanes.
            // The unchecked inline block retains parameter_events' filtering.
            if let Some(lane) = self.lanes.get_mut(event.lane as usize) {
                lane.count += 1;
            }
        }
        let mut start = 0;
        for lane in &mut self.lanes {
            lane.start = start;
            start += lane.count;
        }
        // Stable bucketing preserves input order within each canonical lane.
        // The entire input extent is admitted before any native delivery.
        for (index, event) in events.iter().enumerate() {
            if let Some(lane) = self.lanes.get_mut(event.lane as usize) {
                let destination = lane.start + lane.written;
                self.events[destination] = index;
                lane.written += 1;
            }
        }
        Ok(())
    }

    pub(super) fn indices(&self, lane: usize) -> &[usize] {
        let lane = &self.lanes[lane];
        &self.events[lane.start..lane.start + lane.written]
    }

    pub(super) fn is_single(&self, lane: usize) -> bool {
        self.lanes[lane].count == 1
    }

    pub(super) fn mapped_input_allowed(&self, id: u32) -> Result<bool, AudioProcessorHostError> {
        let index = self.mapped_lanes.binary_search_by_key(&id, |&(id, _)| id).map_err(|_| {
            invalid("VST3 MIDI assignment targets an unknown or read-only parameter")
        })?;
        // The same explicit author curve wins over incoming performance controls.
        // Empty author lanes already cede authority to native state.
        Ok(self.mapped_lanes[index].1.is_none_or(|lane| self.indices(lane).is_empty()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processor_isolation::measure_host_allocations_for_test;

    fn index(lanes: usize) -> ParameterInputIndex {
        ParameterInputIndex {
            lanes: (0..lanes).map(|descriptor| Lane { descriptor, ..Lane::default() }).collect(),
            events: vec![0; ParameterInputIndex::event_capacity(lanes, MAX_EVENTS_PER_BLOCK)],
            mapped_lanes: Vec::new(),
        }
    }

    #[test]
    fn event_buckets_preserve_original_order_and_clear_every_later_block() {
        let mut index = index(3);
        let events = [(2, 7), (0, 0), (2, 0), (1, 3), (0, 1)]
            .map(|(lane, sample_offset)| SharedParameterEvent { lane, sample_offset, value: 0.25 });
        let ((), allocations) =
            measure_host_allocations_for_test(|| index.prepare(&events).unwrap());
        assert_eq!(allocations, [0; 4]);
        assert_eq!(index.indices(0), [1, 4]);
        assert_eq!(index.indices(1), [3]);
        assert_eq!(index.indices(2), [0, 2]);
        assert!(!index.is_single(0) && index.is_single(1) && !index.is_single(2));
        for lane in 0..3 {
            assert_eq!(index.descriptor(lane), lane);
        }
        index.prepare(&[]).unwrap();
        for lane in 0..3 {
            assert!(index.indices(lane).is_empty());
            assert!(!index.is_single(lane));
        }
        index.prepare(&events[..1]).unwrap();
        assert_eq!(index.indices(2), [0]);
        assert!(index.is_single(2));
        assert!(index.indices(0).is_empty() && index.indices(1).is_empty());
    }

    #[test]
    fn overflow_leaves_the_existing_lane_indices_untouched() {
        let mut index = index(2);
        index
            .prepare(&[SharedParameterEvent { lane: 0, sample_offset: 0, value: 0.5 }])
            .unwrap();
        let mut events = vec![
            SharedParameterEvent { lane: 1, sample_offset: 0, value: 0.25 };
            MAX_EVENTS_PER_BLOCK + 2
        ];
        events.push(SharedParameterEvent { lane: 0, sample_offset: 1, value: 0.75 });
        assert!(index.prepare(&events).is_err());
        assert_eq!(index.indices(0), [0]);
        assert!(index.indices(1).is_empty());
    }

    #[test]
    fn mapped_controls_obey_native_owned_and_explicit_author_lanes() {
        let mut index = index(2);
        index.mapped_lanes = vec![(19, Some(1)), (81, Some(0)), (900, None)];
        index
            .prepare(&[SharedParameterEvent { lane: 1, sample_offset: 0, value: 0.25 }])
            .unwrap();
        assert!(!index.mapped_input_allowed(19).unwrap());
        assert!(index.mapped_input_allowed(81).unwrap());
        assert!(index.mapped_input_allowed(900).unwrap());
        assert!(index.mapped_input_allowed(20).is_err());
        index.prepare(&[]).unwrap();
        assert!(index.mapped_input_allowed(19).unwrap());
    }
}

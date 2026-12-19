//! Small session-local forward frame ring for continuous Preview playback.
//!
//! The ring owns exact presentation-interval lookup, LRU promotion, and
//! fixed-capacity eviction. It is deliberately session-local, byte-bounded,
//! and cannot serve scrub/still requests or become a second process-wide frame
//! cache.

use super::*;

struct PreviewPlaybackRingEntry {
    extent: DecodedTemporalExtent,
    frame: PreviewDecodedFramePayload,
    reserved_bytes: usize,
}

pub(super) struct PreviewPlaybackRing {
    capacity: usize,
    byte_budget: usize,
    reserved_bytes: usize,
    entries: VecDeque<PreviewPlaybackRingEntry>,
}

impl PreviewPlaybackRing {
    pub(super) fn new(capacity: usize, byte_budget: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            byte_budget: byte_budget.max(1),
            reserved_bytes: 0,
            entries: VecDeque::new(),
        }
    }

    pub(super) fn get(
        &mut self,
        target_pts: i64,
    ) -> Option<(DecodedTemporalExtent, PreviewDecodedFramePayload)> {
        let mut best_index = None;
        let mut best_start = i64::MIN;
        for (index, entry) in self.entries.iter().enumerate() {
            // A frame may have entered the ring at its exact start before
            // the next PTS was known. Never extrapolate a packet duration.
            if entry.extent.start_pts >= best_start
                && entry.extent.covers(target_pts)
                && (entry.extent.start_pts == target_pts || entry.extent.source.confirms_interval())
            {
                best_start = entry.extent.start_pts;
                best_index = Some(index);
            }
        }
        let entry = self.promote(best_index?)?;
        Some((entry.extent, entry.frame.clone()))
    }

    fn promote(&mut self, index: usize) -> Option<&PreviewPlaybackRingEntry> {
        let entry = self.entries.remove(index)?;
        self.entries.push_front(entry);
        self.entries.front()
    }

    /// A confirmed output used in place of a decoded surface is a real
    /// cache use. Otherwise the next insertion can evict both copies.
    pub(super) fn promote_confirmed(&mut self, selected: DecodedTemporalExtent) -> bool {
        if selected.source != PreviewTemporalExtentSource::SuccessorBoundary {
            return false;
        }
        let index = self.entries.iter().position(|entry| {
            entry.extent == selected
                && !matches!(entry.frame, PreviewDecodedFramePayload::NativeGpu(_))
        });
        index.and_then(|i| self.promote(i)).is_some()
    }

    /// The decoder just proved which picture covers a subframe. Match the
    /// whole observed interval, never an estimated duration or just the PTS.
    /// The caller will reinsert the result, so don't promote this entry here.
    pub(super) fn confirmed_pixels(
        &self,
        selected: DecodedTemporalExtent,
    ) -> Option<PreviewDecodedFramePayload> {
        if selected.source != PreviewTemporalExtentSource::SuccessorBoundary {
            return None;
        }
        let mut frame = self.entries.iter().find(|entry| entry.extent == selected)?.frame.clone();
        // The ring holds materialization results before request diagnostics.
        // Keep the pixel contract, but charge no conversion to this request.
        let diagnostics = match &mut frame {
            PreviewDecodedFramePayload::CpuRgba(frame) => &mut frame.diagnostics,
            PreviewDecodedFramePayload::CpuFloat(frame) => &mut frame.diagnostics,
            PreviewDecodedFramePayload::CpuUnorm16(frame) => &mut frame.diagnostics,
            PreviewDecodedFramePayload::CpuYuv(frame) => &mut frame.diagnostics,
            PreviewDecodedFramePayload::NativeGpu(_) => return None,
        };
        diagnostics.stage_durations = PreviewDecodeStageDurations::default();
        Some(frame)
    }

    /// A scaled picture can be cached before the decoder sees its successor.
    /// Refresh its interval without treating the observation as a cache use.
    pub(super) fn confirm_extent(&mut self, extent: DecodedTemporalExtent) {
        if extent.source == PreviewTemporalExtentSource::SuccessorBoundary
            && let Some(entry) =
                self.entries.iter_mut().find(|entry| entry.extent.start_pts == extent.start_pts)
        {
            entry.extent = extent;
        }
    }

    pub(super) fn put(
        &mut self,
        extent: DecodedTemporalExtent,
        frame: impl Into<PreviewDecodedFramePayload>,
    ) -> bool {
        let frame = frame.into();
        let reserved_bytes = frame.reserved_cpu_bytes();
        if let Some(index) =
            self.entries.iter().position(|entry| entry.extent.start_pts == extent.start_pts)
            && let Some(replaced) = self.entries.remove(index)
        {
            self.reserved_bytes = self.reserved_bytes.saturating_sub(replaced.reserved_bytes);
        }
        if reserved_bytes > self.byte_budget {
            return false;
        }
        self.reserved_bytes = self.reserved_bytes.saturating_add(reserved_bytes);
        self.entries
            .push_front(PreviewPlaybackRingEntry { extent, frame, reserved_bytes });
        while self.entries.len() > self.capacity || self.reserved_bytes > self.byte_budget {
            let Some(evicted) = self.entries.pop_back() else {
                break;
            };
            self.reserved_bytes = self.reserved_bytes.saturating_sub(evicted.reserved_bytes);
        }
        self.entries
            .front()
            .is_some_and(|entry| entry.extent.start_pts == extent.start_pts)
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.reserved_bytes = 0;
    }

    #[cfg(test)]
    pub(super) fn reserved_bytes(&self) -> usize {
        self.reserved_bytes
    }
}

//! Bounded session-local ownership for decoded temporal candidates.
//!
//! FFmpeg decodes inter-frame GOPs in presentation batches. Playback prefetch
//! may therefore advance the codec beyond a visible request that is still in
//! the scheduler, while reverse playback necessarily scans a GOP forward.
//! This window retains a byte- and entry-bounded set of decoded surfaces so
//! either access pattern can reuse those pictures without seeking the same GOP
//! again.

use std::collections::VecDeque;

pub(super) struct DecodedSurfaceWindow<T> {
    capacity: usize,
    byte_budget: usize,
    reserved_bytes: usize,
    entries: VecDeque<DecodedSurfaceWindowEntry<T>>,
}

struct DecodedSurfaceWindowEntry<T> {
    pts: i64,
    reserved_bytes: usize,
    value: T,
}

impl<T> DecodedSurfaceWindow<T> {
    pub(super) fn new(capacity: usize, byte_budget: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            byte_budget: byte_budget.max(1),
            reserved_bytes: 0,
            entries: VecDeque::new(),
        }
    }

    pub(super) fn insert(&mut self, pts: i64, reserved_bytes: usize, value: T) -> bool {
        if reserved_bytes > self.byte_budget {
            return false;
        }
        if let Some(index) = self.entries.iter().position(|entry| entry.pts == pts)
            && let Some(replaced) = self.entries.remove(index)
        {
            self.reserved_bytes = self.reserved_bytes.saturating_sub(replaced.reserved_bytes);
        }
        self.reserved_bytes = self.reserved_bytes.saturating_add(reserved_bytes);
        self.entries.push_back(DecodedSurfaceWindowEntry { pts, reserved_bytes, value });
        while self.entries.len() > self.capacity || self.reserved_bytes > self.byte_budget {
            let Some(evicted) = self.entries.pop_front() else {
                break;
            };
            self.reserved_bytes = self.reserved_bytes.saturating_sub(evicted.reserved_bytes);
        }
        self.entries.back().is_some_and(|entry| entry.pts == pts)
    }

    /// Insert a forward decoder output. Only expose the preceding entry when
    /// both surfaces survived admission and the decoder confirms adjacency.
    /// Insertion order alone cannot prove this after an oversized frame.
    pub(super) fn insert_forward(
        &mut self,
        previous_pts: Option<i64>,
        pts: i64,
        reserved_bytes: usize,
        value: T,
    ) -> Option<&mut T> {
        if !self.insert(pts, reserved_bytes, value) {
            return None;
        }
        let previous = self.entries.iter_mut().nth_back(1)?;
        (Some(previous.pts) == previous_pts && previous.pts < pts).then_some(&mut previous.value)
    }

    // Prefer a confirmed duplicate to the oldest picture. The newest
    // entries are still needed for adjacency and the Playback/Still handoff.
    pub(super) fn release_duplicate(
        &mut self,
        pts: i64,
        reserved_bytes: usize,
        keep_latest: usize,
        mut duplicate: impl FnMut(&T) -> bool,
    ) -> bool {
        if self.entries.len() != self.capacity || self.entries.iter().any(|entry| entry.pts == pts)
        {
            return false;
        }
        let Some(index) = self
            .entries
            .iter()
            .take(self.entries.len().saturating_sub(keep_latest))
            .position(|entry| reserved_bytes <= entry.reserved_bytes && duplicate(&entry.value))
        else {
            return false;
        };
        let Some(entry) = self.entries.remove(index) else {
            return false;
        };
        self.reserved_bytes -= entry.reserved_bytes;
        true
    }

    pub(super) fn restore_older(
        &mut self,
        pts: i64,
        reserved_bytes: usize,
        value: T,
        duplicate: impl FnMut(&T) -> bool,
    ) {
        if self.release_duplicate(pts, reserved_bytes, 2, duplicate) {
            self.entries
                .push_front(DecodedSurfaceWindowEntry { pts, reserved_bytes, value });
            self.reserved_bytes += reserved_bytes;
        }
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|entry| &entry.value)
    }

    pub(super) fn pop_latest(&mut self) -> Option<T> {
        let entry = self.entries.pop_back()?;
        self.reserved_bytes -= entry.reserved_bytes;
        Some(entry.value)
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

#[cfg(test)]
mod tests {
    use super::DecodedSurfaceWindow;

    #[test]
    fn window_evicts_oldest_entries_to_both_bounds() {
        let mut window = DecodedSurfaceWindow::new(3, 8);
        assert!(window.insert(10, 3, "a"));
        assert!(window.insert(20, 3, "b"));
        assert!(window.insert(30, 3, "c"));
        assert_eq!(window.values().copied().collect::<Vec<_>>(), vec!["b", "c"]);
        assert_eq!(window.reserved_bytes(), 6);

        assert!(window.insert(40, 2, "d"));
        assert_eq!(
            window.values().copied().collect::<Vec<_>>(),
            vec!["b", "c", "d"]
        );
        assert_eq!(window.reserved_bytes(), 8);
    }

    #[test]
    fn forward_adjacency_requires_both_outputs_in_the_window() {
        let mut window = DecodedSurfaceWindow::new(3, 8);
        assert_eq!(window.insert_forward(None, 10, 2, "a"), None);
        assert_eq!(
            window.insert_forward(Some(10), 20, 2, "b").as_deref(),
            Some(&"a")
        );
        assert_eq!(window.insert_forward(Some(20), 30, 9, "oversize"), None);
        assert_eq!(window.insert_forward(Some(30), 40, 2, "d"), None);
        assert_eq!(window.insert_forward(Some(40), 35, 2, "reordered"), None);
        assert_eq!(window.insert_forward(Some(35), 35, 2, "duplicate"), None);
        assert_eq!(
            window.insert_forward(Some(35), 50, 8, "evicts predecessor"),
            None
        );
        assert_eq!(
            window.values().copied().collect::<Vec<_>>(),
            vec!["evicts predecessor"]
        );
    }

    #[test]
    fn drain_can_trade_a_duplicate_for_a_missing_predecessor() {
        let mut window = DecodedSurfaceWindow::new(4, 16);
        for pts in [10, 20, 30, 40] {
            assert!(window.insert(pts, 4, pts));
        }
        // The cursor also owns 20. Keep 10 for the later subframe.
        assert!(window.release_duplicate(50, 4, 1, |pts| *pts == 20));
        assert_eq!(
            window.insert_forward(Some(40), 50, 4, 50).as_deref(),
            Some(&40)
        );
        assert_eq!(
            window.values().copied().collect::<Vec<_>>(),
            [10, 30, 40, 50]
        );
        assert_eq!(window.reserved_bytes(), 16);

        // The cursor moves to 30. Move its former neighbor back into the
        // window while preserving the two latest outputs for Still.
        window.restore_older(20, 3, 20, |pts| *pts == 30);
        assert_eq!(
            window.values().copied().collect::<Vec<_>>(),
            [20, 10, 40, 50]
        );
        assert_eq!(window.reserved_bytes(), 15);
        assert_eq!(window.pop_latest(), Some(50));
        assert_eq!(window.pop_latest(), Some(40));
        assert_eq!(window.reserved_bytes(), 7);
    }

    #[test]
    fn exchanging_candidates_never_displaces_protected_or_smaller_entries() {
        let mut window = DecodedSurfaceWindow::new(3, 12);
        assert!(window.insert(10, 4, 10));
        assert!(!window.release_duplicate(20, 4, 1, |_| true));
        assert!(window.insert(20, 4, 20));
        assert!(window.insert(30, 4, 30));
        assert!(!window.release_duplicate(10, 4, 1, |_| true));
        assert!(!window.release_duplicate(40, 4, 1, |v| *v == 30));
        assert!(!window.release_duplicate(40, 5, 1, |_| true));
        window.restore_older(5, 4, 5, |v| *v != 10);
        window.restore_older(5, 5, 5, |_| true);
        window.restore_older(20, 4, 20, |_| true);
        assert_eq!(window.values().copied().collect::<Vec<_>>(), [10, 20, 30]);
        assert_eq!(window.reserved_bytes(), 12);
    }

    #[test]
    fn oversized_entry_never_displaces_a_usable_window() {
        let mut window = DecodedSurfaceWindow::new(2, 4);
        assert!(window.insert(10, 2, "a"));
        assert!(!window.insert(20, 5, "oversized"));
        assert_eq!(window.values().copied().collect::<Vec<_>>(), vec!["a"]);
        assert_eq!(window.reserved_bytes(), 2);
    }
}

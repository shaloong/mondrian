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
    fn oversized_entry_never_displaces_a_usable_window() {
        let mut window = DecodedSurfaceWindow::new(2, 4);
        assert!(window.insert(10, 2, "a"));
        assert!(!window.insert(20, 5, "oversized"));
        assert_eq!(window.values().copied().collect::<Vec<_>>(), vec!["a"]);
        assert_eq!(window.reserved_bytes(), 2);
    }
}

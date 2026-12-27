//! Evictable raster backing owned by one OpenFX processor instance.

use std::sync::{Arc, Mutex};

use super::{source_frames::ReusableSourceMapping, writable_attachment::WritableAttachment};

// Bound retained file handles even for tiny tiles. Further simultaneous inputs
// still use ordinary transient delivery. No raster is allocated up front.
pub(super) const MAX_RETAINED_SOURCES: usize = 8;

/// One instance shares its optional backing grant across concurrent Source
/// loans and one complete-image Output. A loan pins its slot until the
/// matching terminal or worker retirement releases the outstanding use.
#[derive(Clone, Debug, Default)]
pub(crate) struct OpenFxImageScratch(Arc<Mutex<ScratchState>>);

#[derive(Debug, Default)]
struct ScratchState {
    sources: [Option<SourceSlot>; MAX_RETAINED_SOURCES],
    output: Option<(Arc<WritableAttachment>, usize)>,
    output_charged_at_entry: bool,
    limit: usize,
}

#[derive(Debug)]
struct SourceSlot {
    mapping: Arc<ReusableSourceMapping>,
    charged_at_entry: bool,
}

impl ScratchState {
    fn retained_bytes(&self) -> usize {
        self.sources.iter().flatten().map(|slot| slot.mapping.bytes).sum::<usize>()
            + self.output.as_ref().map_or(0, |(_, bytes)| *bytes)
    }
}

impl OpenFxImageScratch {
    pub(crate) const fn fixed_bytes() -> usize {
        std::mem::size_of::<Self>()
            + std::mem::size_of::<Mutex<ScratchState>>()
            + 2 * std::mem::size_of::<usize>()
    }

    pub(crate) fn start_action(&self, limit: usize) -> Self {
        let mut state = self.0.lock().expect("OpenFX image scratch");
        for slot in state.sources.iter_mut().flatten() {
            slot.charged_at_entry = true;
        }
        state.output_charged_at_entry = state.output.is_some();
        state.limit = limit;
        self.clone()
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.0.lock().expect("OpenFX image scratch").retained_bytes()
    }

    #[cfg(test)]
    pub(crate) fn retained_output_bytes(&self) -> usize {
        self.0
            .lock()
            .expect("OpenFX image scratch")
            .output
            .as_ref()
            .map_or(0, |(_, bytes)| *bytes)
    }

    pub(super) fn borrow_output(
        &self,
        logical_bytes: usize,
    ) -> Option<(Arc<WritableAttachment>, bool)> {
        let state = self.0.lock().expect("OpenFX image scratch");
        let (backing, _) = state.output.as_ref()?;
        (backing.logical_bytes() == logical_bytes && Arc::strong_count(backing) == 1)
            .then(|| (Arc::clone(backing), state.output_charged_at_entry))
    }

    pub(super) fn can_allocate_output(&self, bytes: usize) -> bool {
        let state = self.0.lock().expect("OpenFX image scratch");
        state.output.is_none() && bytes <= state.limit.saturating_sub(state.retained_bytes())
    }

    pub(super) fn install_output(&self, backing: Arc<WritableAttachment>, bytes: usize) {
        let mut state = self.0.lock().expect("OpenFX image scratch");
        assert!(state.output.is_none());
        state.output = Some((backing, bytes));
    }

    pub(super) fn abandon_output(&self, backing: &Arc<WritableAttachment>) {
        let mut state = self.0.lock().expect("OpenFX image scratch");
        if state.output.as_ref().is_some_and(|(slot, _)| Arc::ptr_eq(slot, backing)) {
            state.output = None;
            state.output_charged_at_entry = false;
        }
    }

    pub(crate) fn release_idle(&self) -> usize {
        self.release(false)
    }

    pub(crate) fn release_idle_active(&self) -> usize {
        self.release(true)
    }

    fn release(&self, only_active: bool) -> usize {
        let mut state = self.0.lock().expect("OpenFX image scratch");
        let mut released = 0;
        for entry in &mut state.sources {
            if let Some(slot) = entry
                && (!only_active || slot.charged_at_entry)
                && Arc::strong_count(&slot.mapping) == 1
            {
                released += slot.mapping.bytes;
                *entry = None;
            }
        }
        if (!only_active || state.output_charged_at_entry)
            && state.output.as_ref().is_some_and(|(slot, _)| Arc::strong_count(slot) == 1)
        {
            state.output_charged_at_entry = false;
            released += state.output.take().map_or(0, |(_, bytes)| bytes);
        }
        released
    }

    pub(super) fn borrow_idle(&self, bytes: usize) -> Option<(Arc<ReusableSourceMapping>, bool)> {
        let state = self.0.lock().expect("OpenFX image scratch");
        let slot =
            state.sources.iter().flatten().find(|slot| {
                slot.mapping.bytes == bytes && Arc::strong_count(&slot.mapping) == 1
            })?;
        Some((Arc::clone(&slot.mapping), slot.charged_at_entry))
    }

    pub(super) fn can_allocate(&self, bytes: usize) -> bool {
        let state = self.0.lock().expect("OpenFX image scratch");
        // Grow only for overlapping loans. A succession of different tile
        // sizes must not populate a pool of unrelated idle mappings.
        bytes <= state.limit.saturating_sub(state.retained_bytes())
            && state.sources.iter().any(Option::is_none)
            && state.sources.iter().flatten().all(|slot| Arc::strong_count(&slot.mapping) > 1)
    }

    pub(super) fn install(&self, slot: Arc<ReusableSourceMapping>) {
        let mut state = self.0.lock().expect("OpenFX image scratch");
        let entry = state
            .sources
            .iter_mut()
            .find(|slot| slot.is_none())
            .expect("admitted Source slot");
        *entry = Some(SourceSlot { mapping: slot, charged_at_entry: false });
    }
}

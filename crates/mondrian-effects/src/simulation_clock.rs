//! Fixed author-time integration shared by stateful generators.
//!
//! Each immutable prepared evaluator owns its cache. A cache miss (including
//! eviction, an out-of-order render, or a failed publish) affects cost only.
//! Never publish a fractional step, live auxiliary pixels or a partial solve.

use std::sync::{Arc, Mutex};

use mondrian_core::{TimelineTime, TimelineTimeError};

#[derive(Debug, Clone, Copy)]
pub(crate) struct SimulationClock {
    origin: TimelineTime,
    hz: i64,
    tick: i64,
    fraction: f64,
}

impl SimulationClock {
    pub(crate) fn new(
        origin: TimelineTime,
        now: TimelineTime,
        hz: u32,
    ) -> Result<Self, TimelineTimeError> {
        if hz == 0 {
            return Err(TimelineTimeError::ZeroDenominator);
        }
        // Convert only the remainder to floating point. In particular a seek to
        // a period boundary at a distant timeline origin must be exact.
        let elapsed = now.max(origin).checked_sub(origin)?;
        let scaled = i128::from(elapsed.numerator()) * i128::from(hz);
        let den = i128::from(elapsed.denominator());
        Ok(Self {
            origin,
            hz: i64::from(hz),
            tick: i64::try_from(scaled / den).map_err(|_| TimelineTimeError::Overflow)?,
            fraction: ((scaled % den) as f64 / den as f64).min(1.0_f64.next_down()),
        })
    }

    pub(crate) fn tick(self) -> i64 {
        self.tick
    }

    pub(crate) fn fraction(self) -> f64 {
        self.fraction
    }

    pub(crate) fn at(self, tick: i64) -> Result<TimelineTime, TimelineTimeError> {
        self.origin.checked_add(TimelineTime::new(tick, self.hz)?)
    }
}

// Fixed metadata, no allocation during lookup or insertion. A short FIFO
// retains several seek points without making playback order part of identity.
const SLOTS: usize = 8;

#[derive(Debug)]
struct Snapshot<K, S> {
    key: K,
    tick: i64,
    state: Arc<S>,
    bytes: usize,
}

#[derive(Debug)]
pub(crate) struct CheckpointBank<K, S> {
    payload_limit: usize,
    slots: Mutex<[Option<Snapshot<K, S>>; SLOTS]>,
}

impl<K: Eq, S> CheckpointBank<K, S> {
    /// Reserve the bank in the prepared evaluator's retained-resource estimate.
    /// Keys must be inline and cover all dependencies outside frozen author data.
    pub(crate) fn new(capacity_bytes: usize) -> Self {
        Self {
            payload_limit: capacity_bytes.saturating_sub(size_of::<Self>()),
            slots: Mutex::new(std::array::from_fn(|_| None)),
        }
    }

    pub(crate) fn capacity_bytes(&self) -> usize {
        self.payload_limit + size_of::<Self>()
    }

    /// Borrow an immutable checkpoint, releasing the lock before simulation.
    pub(crate) fn restore(&self, key: &K, tick: i64) -> Option<(i64, Arc<S>)> {
        let slots = self.slots.lock().ok()?;
        let hit = slots
            .iter()
            .flatten()
            .filter(|slot| &slot.key == key && slot.tick <= tick)
            .max_by_key(|slot| slot.tick)?;
        Some((hit.tick, Arc::clone(&hit.state)))
    }

    /// The caller charges all owned storage, including S itself. Reject an
    /// oversized snapshot without disturbing other readers or prior results.
    pub(crate) fn publish(&self, key: K, tick: i64, state: Arc<S>, bytes: usize) {
        let Some(bytes) = bytes.max(size_of::<S>()).checked_add(2 * size_of::<usize>()) else {
            return;
        };
        if bytes > self.payload_limit {
            return;
        }
        let Ok(mut slots) = self.slots.lock() else {
            return;
        };
        if slots.iter().flatten().any(|slot| slot.tick == tick && slot.key == key) {
            return;
        }
        slots.rotate_right(1);
        slots[0] = Some(Snapshot { key, tick, state, bytes });
        let mut available = self.payload_limit;
        for slot in slots.iter_mut() {
            if let Some(snapshot) = slot {
                if snapshot.bytes <= available {
                    available -= snapshot.bytes;
                } else {
                    *slot = None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulation_clock_keeps_exact_owner_phase_and_refuses_overflow() {
        let origin = TimelineTime::new(9_000_000_000_000, 1).unwrap();
        let now = origin.checked_add(TimelineTime::new(1001, 24000).unwrap()).unwrap();
        let clock = SimulationClock::new(origin, now, 120).unwrap();
        assert_eq!(clock.tick(), 5);
        assert_eq!(clock.fraction(), 0.005);
        let boundary = clock.at(5).unwrap();
        assert_eq!(
            SimulationClock::new(origin, boundary, 120).unwrap().fraction(),
            0.0
        );
        assert_eq!(
            SimulationClock::new(origin, TimelineTime::ZERO, 120).unwrap().tick(),
            0
        );
        assert!(SimulationClock::new(origin, now, 0).is_err());
        let far = TimelineTime::new(i64::MAX, 1).unwrap();
        assert!(SimulationClock::new(TimelineTime::ZERO, far, 2).is_err());
    }

    #[test]
    fn seek_uses_nearest_prior_checkpoint_only_for_the_same_environment() {
        type Bank = CheckpointBank<u32, u64>;
        let charge = size_of::<u64>() + 2 * size_of::<usize>();
        let budget = size_of::<Bank>() + charge * 2;
        let bank = Bank::new(budget);
        assert_eq!(bank.capacity_bytes(), budget);
        for tick in [14, 8, 8] {
            bank.publish(1, tick, Arc::new(tick as u64), 8);
        }
        assert_eq!(bank.restore(&1, 13).unwrap().0, 8);
        assert_eq!(bank.restore(&1, 14).unwrap().0, 14);
        assert!(bank.restore(&2, 14).is_none());
        assert!(bank.restore(&1, 7).is_none());
        let pinned = bank.restore(&1, 14).unwrap().1;
        bank.publish(2, 17, Arc::new(17), usize::MAX);
        assert_eq!(bank.restore(&1, 14).unwrap().0, 14);
        bank.publish(2, 12, Arc::new(12), 8);
        assert_eq!(bank.restore(&1, 14).unwrap().0, 8);
        assert_eq!(*pinned, 14);
    }
}

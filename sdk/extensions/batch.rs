//! Rust SDK for the batch_v1 clip ABI. Only the worker writes this module's
//! linear memory, between calls. There is no address into the editor process.
#![no_std]

#[path = "../../crates/mondrian-extension-runtime/src/batch.rs"]
mod wire;
use core::sync::atomic::{AtomicU32, Ordering};
pub use wire::{Clip, Time, Timing};
use wire::{MAX_ROWS, WIDTH};

mod guest {
    include!(env!("MONDRIAN_TRANSFORM_SOURCE"));
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}

const WORDS: usize = (WIDTH + wire::TIME_WORDS * 2) * MAX_ROWS;
static BUFFER: [AtomicU32; WORDS] = [const { AtomicU32::new(0) }; WORDS];

// SAFETY: The adapter owns these ABI exports. Wasm offsets are not native pointers.
#[unsafe(no_mangle)]
pub extern "C" fn buffer_v1() -> u32 {
    BUFFER.as_ptr() as u32
}

/// The same allocation has room for an exact-time block after the visual rows.
// SAFETY: this export explicitly opts into the larger input size.
#[unsafe(no_mangle)]
pub extern "C" fn timed_buffer_v1() -> u32 {
    buffer_v1()
}

// SAFETY: No imported capabilities or pointers. Only initialized numeric
// values are exchanged in the statically sized, worker-checked buffer.
#[unsafe(no_mangle)]
pub extern "C" fn propose_v1(count: u32, reads: u32, writes: u32) -> u32 {
    let count = count as usize;
    if !(1..=MAX_ROWS).contains(&count)
        || !(1..=u8::MAX as u32).contains(&reads)
        || !(1..=wire::ALL as u32).contains(&writes)
    {
        return 1;
    }
    let mut inputs = [Clip::default(); MAX_ROWS];
    let mut outputs = [Clip::default(); MAX_ROWS];
    let (visual, timing) = BUFFER.split_at(count * WIDTH);
    let mask = reads as u8 & wire::TIMES;
    for (index, (clip, row)) in
        inputs[..count].iter_mut().zip(visual.chunks_exact(WIDTH)).enumerate()
    {
        let values = core::array::from_fn(|i| f32::from_bits(row[i].load(Ordering::Relaxed)));
        let Some(value) = Clip::checked(values, reads as u8 & wire::ALL) else {
            return 1;
        };
        *clip = value;
        if mask != 0 {
            let words = core::array::from_fn(|i| {
                let offset = (index * wire::TIME_WORDS + i) * 2;
                let lo = timing[offset].load(Ordering::Relaxed);
                let hi = timing[offset + 1].load(Ordering::Relaxed);
                (i64::from(hi) << 32) | i64::from(lo)
            });
            let Some(t) = Timing::checked(words, mask) else {
                return 1;
            };
            clip.timing = t;
        }
    }
    guest::propose(&inputs[..count], &mut outputs[..count]);
    for (clip, row) in outputs[..count].iter().zip(BUFFER.chunks_exact(WIDTH)) {
        if clip.mask() != writes as u8 {
            return 1;
        }
        for (slot, value) in row.iter().zip(clip.pack()) {
            slot.store(value.to_bits(), Ordering::Relaxed);
        }
    }
    0
}

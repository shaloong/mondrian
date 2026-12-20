//! Rust SDK for the batch_v1 clip ABI. Only the worker writes this module's
//! linear memory, between calls. There is no address into the editor process.
#![no_std]

#[path = "../../crates/mondrian-extension-runtime/src/batch.rs"]
mod wire;
use core::sync::atomic::{AtomicU32, Ordering};
pub use wire::Clip;
use wire::{MAX_ROWS, WIDTH};

mod guest {
    include!(env!("MONDRIAN_TRANSFORM_SOURCE"));
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}

static BUFFER: [AtomicU32; WIDTH * MAX_ROWS] = [const { AtomicU32::new(0) }; WIDTH * MAX_ROWS];

// SAFETY: The adapter owns these ABI exports. Wasm offsets are not native pointers.
#[unsafe(no_mangle)]
pub extern "C" fn buffer_v1() -> u32 {
    BUFFER.as_ptr() as u32
}

// SAFETY: No imported capabilities or pointers. Only initialized f32 bit
// patterns are exchanged in the statically sized, worker-checked buffer.
#[unsafe(no_mangle)]
pub extern "C" fn propose_v1(count: u32, reads: u32, writes: u32) -> u32 {
    let count = count as usize;
    if !(1..=MAX_ROWS).contains(&count)
        || !(1..=wire::ALL as u32).contains(&reads)
        || !(1..=wire::ALL as u32).contains(&writes)
    {
        return 1;
    }
    let mut inputs = [Clip::default(); MAX_ROWS];
    let mut outputs = [Clip::default(); MAX_ROWS];
    for (clip, row) in inputs[..count].iter_mut().zip(BUFFER.chunks_exact(WIDTH)) {
        let values = core::array::from_fn(|i| f32::from_bits(row[i].load(Ordering::Relaxed)));
        let Some(value) = Clip::checked(values, reads as u8) else {
            return 1;
        };
        *clip = value;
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

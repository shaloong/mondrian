//! Limit live allocation requests made through the worker's Rust allocator.
//! This covers compilation as well as execution. It is not an RSS limit:
//! stacks, allocator overhead and direct OS allocations are outside it.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const LIMIT: usize = 8 * 1024 * 1024;

// One process handles one job. Never reset the counter while allocations
// might still be live, including allocations made before main.
#[global_allocator]
static HEAP: Heap = Heap { remaining: AtomicUsize::new(LIMIT) };

struct Heap {
    remaining: AtomicUsize,
}

impl Heap {
    fn reserve(&self, bytes: usize) {
        // No synchronization of payload data, only atomic accounting.
        if self.remaining.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(bytes)).is_err() {
            // No formatting, unwinding or allocating cleanup from the allocator.
            // SAFETY: this disposable process owns no persistent resources.
            // The supervisor discards stdout on failure and reaps the process.
            unsafe { libc::_exit(mondrian_extension_runtime::EXIT_REJECTED.into()) }
        }
    }

    fn release(&self, bytes: usize) {
        self.remaining.fetch_add(bytes, Relaxed);
    }
}

// SAFETY: only System creates or frees storage. Layout and pointers are
// forwarded unchanged. The default zeroed allocation and reallocation use
// these same methods, charging both blocks while copying a resized allocation.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.reserve(layout.size());
        // SAFETY: the caller provides a valid non-empty layout.
        let ptr = unsafe { System.alloc(layout) };
        if ptr.is_null() {
            self.release(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: matching live allocation and layout supplied by the caller.
        unsafe { System.dealloc(ptr, layout) };
        self.release(layout.size());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn worker_heap_returns_capacity_for_zeroed_and_resized_blocks() {
        let heap = Heap { remaining: AtomicUsize::new(1024) };
        let original = Layout::from_size_align(64, 16).unwrap();
        let grown = Layout::from_size_align(256, original.align()).unwrap();
        // SAFETY: use one allocator, matching layouts, non-null pointers,
        // a nonzero new size and no access to the original after realloc.
        unsafe {
            let block = heap.alloc_zeroed(original);
            assert!(!block.is_null());
            assert_eq!(block.read(), 0);
            block.write(42);
            assert_eq!(heap.remaining.load(Relaxed), 1024 - original.size());
            let block = heap.realloc(block, original, grown.size());
            assert!(!block.is_null());
            assert_eq!(block.read(), 42);
            assert_eq!(heap.remaining.load(Relaxed), 1024 - grown.size());
            heap.dealloc(block, grown);
        }
        assert_eq!(heap.remaining.load(Relaxed), 1024);
    }

    #[test]
    fn worker_heap_rejects_interpreter_pressure_in_the_disposable_process() {
        const CHILD: &str = "MONDRIAN_TEST_HEAP_CHILD";
        if let Some(mode) = std::env::var_os(CHILD) {
            // This otherwise valid scalar also requires a page of guest memory.
            let code = b"\0asm\x01\0\0\0\x01\x07\x01\x60\x02\x7f\x7d\x01\x7d\x03\x02\x01\0\x05\x04\x01\x01\x01\x01\x07\x0d\x01\x09transform\0\0\x0a\x06\x01\x04\0\x20\x01\x0b";
            if mode == "pressure" {
                // Leave less than a page. A normal validation error would
                // panic below and have a different status from a budget exit.
                HEAP.reserve(HEAP.remaining.load(Relaxed) - 32 * 1024);
            }
            crate::interpret(crate::Job::Scalar(None), code).unwrap();
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let name = std::thread::current().name().unwrap().to_owned();
        for (mode, expected) in [
            ("pressure", mondrian_extension_runtime::EXIT_REJECTED),
            ("normal", 0),
        ] {
            let child =
                Command::new(&exe).args(["--exact", &name]).env(CHILD, mode).output().unwrap();
            assert_eq!(child.status.code(), Some(expected.into()), "{child:?}");
            if expected == 0 {
                assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
            }
        }
    }
}

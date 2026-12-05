//! The largest single allocation that a piece of code makes.
//!
//! A binary that runs [`crate::ipc_frame`] installs [`LargestAllocation`]
//! as its global allocator. The target then shows that a frame it
//! refuses took no buffer of the size the frame declared.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// The system allocator, and a record for each thread of the largest
/// block asked for.
pub struct LargestAllocation;

thread_local! {
    // A `const` cell with no destructor: reading it allocates nothing,
    // so the allocator can read it.
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

fn note(size: usize) {
    // Late in the exit of a thread the record is gone; that allocation
    // is no one's to measure.
    let _ = LARGEST.try_with(|largest| {
        if size > largest.get() {
            largest.set(size);
        }
    });
}

// SAFETY: every call goes to the system allocator with the arguments it
// came with; the record of the size changes nothing that it returns.
unsafe impl GlobalAlloc for LargestAllocation {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        // SAFETY: the caller's contract for `alloc` is the one of `System`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        // SAFETY: the caller's contract for `alloc_zeroed` is the one of `System`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size);
        // SAFETY: `ptr` came from this allocator, which is `System`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from this allocator, which is `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// Runs `body` and gives its result with the largest single block that
/// it asked for on this thread.
pub fn largest_in<T>(body: impl FnOnce() -> T) -> (T, usize) {
    let outer = LARGEST.with(|largest| largest.replace(0));
    let value = body();
    let inner = LARGEST.with(|largest| largest.replace(outer.max(largest.get())));
    (value, inner)
}

/// Whether this binary installed [`LargestAllocation`]. Without it every
/// measure is zero, and a check of a size would pass on no evidence.
pub fn installed() -> bool {
    const PROBE: usize = 4096;
    let (_, largest) = largest_in(|| std::hint::black_box(Vec::<u8>::with_capacity(PROBE)));
    largest >= PROBE
}

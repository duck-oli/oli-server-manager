//! Counts what the tests take from the memory, each thread for itself: so a test
//! can say how often something was done instead of how long it took.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

/// From this size on a piece is a large one: half the room of a datagram.
const LARGE: usize = 32 << 10;

thread_local! {
    static ALL: Cell<usize> = const { Cell::new(0) };
    static LARGE_ONES: Cell<usize> = const { Cell::new(0) };
}

struct Counted;

fn count(size: usize) {
    // Not where a thread ends, and its counts are gone.
    let _ = ALL.try_with(|all| all.set(all.get() + 1));
    if size >= LARGE {
        let _ = LARGE_ONES.try_with(|large| large.set(large.get() + 1));
    }
}

// SAFETY: all of it is the system's, which is only counted.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: as the caller says.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: as the caller says.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, old: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size);
        // SAFETY: as the caller says.
        unsafe { System.realloc(old, layout, size) }
    }

    unsafe fn dealloc(&self, old: *mut u8, layout: Layout) {
        // SAFETY: as the caller says.
        unsafe { System.dealloc(old, layout) }
    }
}

#[global_allocator]
static COUNTED: Counted = Counted;

/// How many pieces this thread has taken so far.
pub fn all() -> usize {
    ALL.with(Cell::get)
}

/// And how many of them were large.
pub fn large() -> usize {
    LARGE_ONES.with(Cell::get)
}

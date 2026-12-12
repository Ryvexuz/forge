mod dispatch;

use std::alloc::{GlobalAlloc, Layout, System};
use std::process::ExitCode;

use dispatch::alloc_stats;

pub struct CountingAllocator;

#[global_allocator]
static GLOBAL_ALLOC: CountingAllocator = CountingAllocator;

// SAFETY: `CountingAllocator` delegates all allocation/deallocation calls directly to `System`.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Delegates directly to System allocator.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            alloc_stats::record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Delegates directly to System allocator for pointer allocated by System.
        unsafe { System.dealloc(ptr, layout) };
        alloc_stats::record_dealloc(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: Delegates directly to System allocator.
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            if new_size >= layout.size() {
                alloc_stats::record_alloc(new_size - layout.size());
            } else {
                alloc_stats::record_dealloc(layout.size() - new_size);
            }
        }
        new_ptr
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    ExitCode::from(dispatch::dispatch(&args))
}

//! Concurrent first callers of `gpu::shared_context` must open exactly one device.
//!
//! This is its own test binary so no other test holds a shared context when the threads race.
//! When creation ran outside the cache lock, each racer opened its own `wgpu` instance and
//! device and the losers dropped theirs at once. That `vkDestroyDevice` overlapped the winner's
//! labeled-object creation and crashed Vulkan-Loader 1.4.341 inside
//! `vkSetDebugUtilsObjectNameEXT`.

use std::sync::{Arc, Barrier};

#[test]
fn concurrent_first_callers_open_one_shared_device() {
    const THREADS: usize = 8;
    let before = gpu::gpu_contexts_created();
    let barrier = Arc::new(Barrier::new(THREADS));
    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                gpu::shared_context().expect("shared_context")
            })
        })
        .collect();
    let contexts: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().expect("shared_context thread panicked"))
        .collect();

    for ctx in &contexts[1..] {
        assert!(
            Arc::ptr_eq(&contexts[0], ctx),
            "all concurrent callers must share one GpuContext"
        );
    }
    assert_eq!(
        gpu::gpu_contexts_created() - before,
        1,
        "concurrent first callers must open exactly one wgpu device, not throwaway duplicates"
    );
}

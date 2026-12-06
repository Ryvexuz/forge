use std::sync::atomic::{AtomicUsize, Ordering};

static CUR_ALLOC: AtomicUsize = AtomicUsize::new(0);
static PEAK_ALLOC: AtomicUsize = AtomicUsize::new(0);

#[allow(dead_code)]
pub fn record_alloc(size: usize) {
    let cur = CUR_ALLOC.fetch_add(size, Ordering::Relaxed) + size;
    PEAK_ALLOC.fetch_max(cur, Ordering::Relaxed);
}

#[allow(dead_code)]
pub fn record_dealloc(size: usize) {
    CUR_ALLOC.fetch_sub(size, Ordering::Relaxed);
}

pub fn reset_peak_alloc() {
    let cur = CUR_ALLOC.load(Ordering::Relaxed);
    PEAK_ALLOC.store(cur, Ordering::Relaxed);
}

pub fn peak_alloc_bytes() -> usize {
    PEAK_ALLOC.load(Ordering::Relaxed)
}

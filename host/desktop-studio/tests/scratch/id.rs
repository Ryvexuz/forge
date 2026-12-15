use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

pub fn unique_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    // The counter separates calls in one clock tick. The timestamp covers PID reuse.
    let pid = std::process::id();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{pid}-{stamp}-{seq}")
}

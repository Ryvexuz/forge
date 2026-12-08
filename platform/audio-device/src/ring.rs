//! Lock-free, bounded single-producer single-consumer (SPSC) audio ring buffer & callback fence.
//!
//! Callback operations (`push_slice`, `pop_slice`, `latch_error`) NEVER allocate heap memory,
//! lock a mutex, write files, or log. Shutdown/device-loss transitions use atomic release/acquire
//! state plus an explicit active-callback reference count so no teardown drops shared buffers while
//! a callback is in flight.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// Fixed-capacity SPSC ring for real-time audio callbacks (zero allocations after creation).
pub struct SpscRing<T: Copy + Default> {
    slots: Box<[UnsafeCell<T>]>,
    mask_len: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
    overflows: AtomicU64,
    underflows: AtomicU64,
    error_latched: AtomicBool,
}

// SAFETY: Single-producer writes only at `[head]`, single-consumer reads only at `[tail]`,
// synchronized with Acquire/Release loads/stores on `head` and `tail`.
unsafe impl<T: Copy + Default + Send> Send for SpscRing<T> {}
// SAFETY: `head` is written only by consumer, `tail` only by producer; distinct cells accessed per index.
unsafe impl<T: Copy + Default + Send> Sync for SpscRing<T> {}

impl<T: Copy + Default> SpscRing<T> {
    /// Allocates one fixed power-of-two capacity + 1 backing slot upfront (rounded up from `min_cap`).
    #[must_use]
    pub fn new(min_cap: usize) -> Self {
        let cap = min_cap.max(2);
        let total = cap + 1;
        let vec: Vec<UnsafeCell<T>> = (0..total).map(|_| UnsafeCell::new(T::default())).collect();
        Self {
            slots: vec.into_boxed_slice(),
            mask_len: total,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            overflows: AtomicU64::new(0),
            underflows: AtomicU64::new(0),
            error_latched: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.mask_len - 1
    }

    #[must_use]
    pub fn len(&self) -> usize {
        let h = self.head.load(Ordering::Acquire);
        let t = self.tail.load(Ordering::Acquire);
        if t >= h {
            t - h
        } else {
            self.mask_len - (h - t)
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Enqueues up to `items.len()` elements without blocking or allocating; returns pushed count.
    /// Increments overflow counter if the ring lacks room for the full slice.
    pub fn push_slice(&self, items: &[T]) -> usize {
        let h = self.head.load(Ordering::Acquire);
        let t = self.tail.load(Ordering::Relaxed);
        let used = if t >= h { t - h } else { self.mask_len - (h - t) };
        let free = (self.mask_len - 1) - used;
        let n = items.len().min(free);
        if n < items.len() {
            self.overflows.fetch_add(1, Ordering::Relaxed);
            self.error_latched.store(true, Ordering::Release);
        }
        let mut idx = t;
        for &item in &items[..n] {
            // SAFETY: Single producer owns slots between `tail` and `head - 1`; `idx < mask_len`.
            unsafe { *self.slots[idx].get() = item };
            idx += 1;
            if idx == self.mask_len {
                idx = 0;
            }
        }
        self.tail.store(idx, Ordering::Release);
        n
    }

    /// Dequeues up to `dst.len()` elements without blocking or allocating; returns popped count.
    pub fn pop_slice(&self, dst: &mut [T]) -> usize {
        let t = self.tail.load(Ordering::Acquire);
        let h = self.head.load(Ordering::Relaxed);
        let avail = if t >= h { t - h } else { self.mask_len - (h - t) };
        let n = dst.len().min(avail);
        if n < dst.len() {
            self.underflows.fetch_add(1, Ordering::Relaxed);
            self.error_latched.store(true, Ordering::Release);
        }
        let mut idx = h;
        for out in &mut dst[..n] {
            // SAFETY: Single consumer reads only committed slots published via Release on `tail`.
            *out = unsafe { *self.slots[idx].get() };
            idx += 1;
            if idx == self.mask_len {
                idx = 0;
            }
        }
        self.head.store(idx, Ordering::Release);
        n
    }

    #[must_use]
    pub fn overflows(&self) -> u64 {
        self.overflows.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn underflows(&self) -> u64 {
        self.underflows.load(Ordering::Relaxed)
    }

    pub fn latch_error(&self) {
        self.error_latched.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn has_error(&self) -> bool {
        self.error_latched.load(Ordering::Acquire)
    }
}

/// Real-time callback lifecycle coordinator preventing callback use-after-shutdown or device reset races.
pub struct StreamLifecycle {
    running: AtomicBool,
    device_lost: AtomicBool,
    in_flight: AtomicUsize,
}

impl Default for StreamLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamLifecycle {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            running: AtomicBool::new(true),
            device_lost: AtomicBool::new(false),
            in_flight: AtomicUsize::new(0),
        }
    }

    /// Tries to enter a real-time callback slice; returns `false` if stopping or device was lost.
    #[must_use]
    pub fn enter_callback(&self) -> Option<CallbackGuard<'_>> {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        if !self.running.load(Ordering::Acquire) || self.device_lost.load(Ordering::Acquire) {
            self.in_flight.fetch_sub(1, Ordering::Release);
            return None;
        }
        Some(CallbackGuard { owner: self })
    }

    pub fn signal_device_loss(&self) {
        self.device_lost.store(true, Ordering::Release);
        self.running.store(false, Ordering::Release);
    }

    /// Signals stop and waits up to `grace` for active callback invocations to drain.
    pub fn shutdown_and_wait(&self, grace: std::time::Duration) -> bool {
        self.running.store(false, Ordering::Release);
        let deadline = std::time::Instant::now() + grace;
        while self.in_flight.load(Ordering::Acquire) > 0 {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }

    #[must_use]
    pub fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }
}

pub struct CallbackGuard<'a> {
    owner: &'a StreamLifecycle,
}

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        self.owner.in_flight.fetch_sub(1, Ordering::Release);
    }
}

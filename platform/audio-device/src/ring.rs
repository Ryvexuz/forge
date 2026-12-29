//! Lock-free, bounded single-producer single-consumer (SPSC) audio ring buffer & callback fence.
//!
//! Callback operations (`push_slice`, `pop_slice`, `latch_error`) NEVER allocate heap memory,
//! lock a mutex, write files, or log. Shutdown/device-loss transitions use atomic release/acquire
//! state plus an explicit active-callback reference count so no teardown drops shared buffers while
//! a callback is in flight.

use std::cell::{Cell, UnsafeCell};
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

struct SpscRingInner<T: Copy + Default> {
    slots: Box<[UnsafeCell<T>]>,
    mask_len: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
    overflows: AtomicU64,
    underflows: AtomicU64,
    error_latched: AtomicBool,
}

impl<T: Copy + Default> SpscRingInner<T> {
    fn new(min_cap: usize) -> Self {
        let cap = min_cap.max(2);
        let total = cap.checked_add(1).expect("SpscRing capacity overflow");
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

    fn capacity(&self) -> usize {
        self.mask_len - 1
    }

    fn len(&self) -> usize {
        let h = self.head.load(Ordering::Acquire);
        let t = self.tail.load(Ordering::Acquire);
        if t >= h {
            t - h
        } else {
            self.mask_len - (h - t)
        }
    }

    /// # Safety
    /// Caller must be the sole concurrent producer (`tail` writer).
    unsafe fn push_slice_unchecked(&self, items: &[T]) -> usize {
        let h = self.head.load(Ordering::Acquire);
        let t = self.tail.load(Ordering::Relaxed);
        let used = if t >= h {
            t - h
        } else {
            self.mask_len - (h - t)
        };
        let free = (self.mask_len - 1) - used;
        let n = items.len().min(free);
        if n < items.len() {
            self.overflows.fetch_add(1, Ordering::Relaxed);
            self.error_latched.store(true, Ordering::Release);
        }
        if n == 0 {
            return 0;
        }
        let first = n.min(self.mask_len - t);
        let second = n - first;
        // SAFETY: Sole producer writes only unconsumed slots `[tail .. head - 1)` before `tail` Release.
        // `UnsafeCell<T>` is `#[repr(transparent)]`, so contiguous `[UnsafeCell<T>]` has identical
        // layout to `[T]` and `items` does not alias `self.slots`.
        unsafe {
            let base = self.slots.as_ptr().cast::<T>().cast_mut();
            std::ptr::copy_nonoverlapping(items.as_ptr(), base.add(t), first);
            if second > 0 {
                std::ptr::copy_nonoverlapping(items.as_ptr().add(first), base, second);
            }
        }
        let next_t = if second > 0 {
            second
        } else {
            let end = t + first;
            if end == self.mask_len { 0 } else { end }
        };
        self.tail.store(next_t, Ordering::Release);
        n
    }

    /// # Safety
    /// Caller must be the sole concurrent producer (`tail` writer).
    unsafe fn try_push_slice_unchecked(&self, items: &[T]) -> bool {
        let h = self.head.load(Ordering::Acquire);
        let t = self.tail.load(Ordering::Relaxed);
        let used = if t >= h {
            t - h
        } else {
            self.mask_len - (h - t)
        };
        let free = (self.mask_len - 1) - used;
        let n = items.len();
        if n > free {
            self.overflows.fetch_add(1, Ordering::Relaxed);
            self.error_latched.store(true, Ordering::Release);
            return false;
        }
        if n == 0 {
            return true;
        }
        let first = n.min(self.mask_len - t);
        let second = n - first;
        // SAFETY: Sole producer writes only unconsumed slots `[tail .. head - 1)` before `tail` Release.
        // `UnsafeCell<T>` is `#[repr(transparent)]`, so contiguous `[UnsafeCell<T>]` has identical
        // layout to `[T]` and `items` does not alias `self.slots`.
        unsafe {
            let base = self.slots.as_ptr().cast::<T>().cast_mut();
            std::ptr::copy_nonoverlapping(items.as_ptr(), base.add(t), first);
            if second > 0 {
                std::ptr::copy_nonoverlapping(items.as_ptr().add(first), base, second);
            }
        }
        let next_t = if second > 0 {
            second
        } else {
            let end = t + first;
            if end == self.mask_len { 0 } else { end }
        };
        self.tail.store(next_t, Ordering::Release);
        true
    }

    /// # Safety
    /// Caller must be the sole concurrent consumer (`head` writer).
    unsafe fn pop_slice_unchecked(&self, dst: &mut [T]) -> usize {
        let t = self.tail.load(Ordering::Acquire);
        let h = self.head.load(Ordering::Relaxed);
        let avail = if t >= h {
            t - h
        } else {
            self.mask_len - (h - t)
        };
        let n = dst.len().min(avail);
        if n < dst.len() {
            self.underflows.fetch_add(1, Ordering::Relaxed);
            self.error_latched.store(true, Ordering::Release);
        }
        if n == 0 {
            return 0;
        }
        let first = n.min(self.mask_len - h);
        let second = n - first;
        // SAFETY: Sole consumer reads only committed slots published via Release on `tail`.
        // `UnsafeCell<T>` is `#[repr(transparent)]`, so contiguous `[UnsafeCell<T>]` has identical
        // layout to `[T]` and `dst` does not alias `self.slots`.
        unsafe {
            let base = self.slots.as_ptr().cast::<T>();
            std::ptr::copy_nonoverlapping(base.add(h), dst.as_mut_ptr(), first);
            if second > 0 {
                std::ptr::copy_nonoverlapping(base, dst.as_mut_ptr().add(first), second);
            }
        }
        let next_h = if second > 0 {
            second
        } else {
            let end = h + first;
            if end == self.mask_len { 0 } else { end }
        };
        self.head.store(next_h, Ordering::Release);
        n
    }
}

/// Fixed-capacity SPSC ring for real-time audio callbacks (zero allocations after creation).
///
/// `SpscRing` is `Send` but intentionally `!Sync`, preventing unsound multi-producer or
/// multi-consumer sharing via `&SpscRing`. Call [`SpscRing::into_split`] to move producer and
/// consumer endpoints onto separate threads.
///
/// ```compile_fail
/// use audio_device::ring::SpscRing;
/// let ring = SpscRing::<f32>::new(16);
/// std::thread::scope(|s| {
///     s.spawn(|| { let _ = ring.push_slice(&[1.0]); });
///     s.spawn(|| { let _ = ring.push_slice(&[2.0]); });
/// });
/// ```
pub struct SpscRing<T: Copy + Default> {
    inner: Arc<SpscRingInner<T>>,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: `SpscRing<T>` is `!Sync`, so an unsplit handle can only move uniquely between threads.
unsafe impl<T: Copy + Default + Send> Send for SpscRing<T> {}

/// Exclusive producer endpoint returned by [`SpscRing::into_split`]. Intentionally `!Sync` and `!Clone`.
///
/// ```compile_fail
/// use audio_device::ring::SpscRing;
/// let (mut tx, _rx) = SpscRing::<f32>::new(16).into_split();
/// fn assert_sync<T: Sync>(_: &T) {}
/// assert_sync(&tx);
/// ```
pub struct SpscProducer<T: Copy + Default> {
    inner: Arc<SpscRingInner<T>>,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: Only one `SpscProducer` exists per ring; `&mut self` prevents concurrent producer calls
// and `tail` Release pairs with `SpscConsumer` `tail` Acquire.
unsafe impl<T: Copy + Default + Send> Send for SpscProducer<T> {}

/// Exclusive consumer endpoint returned by [`SpscRing::into_split`]. Intentionally `!Sync` and `!Clone`.
///
/// ```compile_fail
/// use audio_device::ring::SpscRing;
/// let (_tx, mut rx) = SpscRing::<f32>::new(16).into_split();
/// fn assert_sync<T: Sync>(_: &T) {}
/// assert_sync(&rx);
/// ```
pub struct SpscConsumer<T: Copy + Default> {
    inner: Arc<SpscRingInner<T>>,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: Only one `SpscConsumer` exists per ring; `&mut self` prevents concurrent consumer calls
// and `head` Release pairs with `SpscProducer` `head` Acquire.
unsafe impl<T: Copy + Default + Send> Send for SpscConsumer<T> {}

impl<T: Copy + Default> SpscRing<T> {
    /// Allocates one fixed capacity + 1 backing slot upfront (clamped to `min_cap.max(2)`).
    #[must_use]
    pub fn new(min_cap: usize) -> Self {
        Self {
            inner: Arc::new(SpscRingInner::new(min_cap)),
            _not_sync: PhantomData,
        }
    }

    /// Splits the ring into exclusive `!Sync` producer and consumer endpoints for cross-thread SPSC use.
    #[must_use]
    pub fn into_split(self) -> (SpscProducer<T>, SpscConsumer<T>) {
        let inner = self.inner;
        (
            SpscProducer {
                inner: Arc::clone(&inner),
                _not_sync: PhantomData,
            },
            SpscConsumer {
                inner,
                _not_sync: PhantomData,
            },
        )
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Enqueues up to `items.len()` elements without blocking or allocating; returns pushed count.
    /// Increments overflow counter if the ring lacks room for the full slice.
    pub fn push_slice(&self, items: &[T]) -> usize {
        // SAFETY: `SpscRing` is `!Sync` and unsplit, so no other thread can concurrently push or pop.
        unsafe { self.inner.push_slice_unchecked(items) }
    }

    /// Dequeues up to `dst.len()` elements without blocking or allocating; returns popped count.
    pub fn pop_slice(&self, dst: &mut [T]) -> usize {
        // SAFETY: `SpscRing` is `!Sync` and unsplit, so no other thread can concurrently push or pop.
        unsafe { self.inner.pop_slice_unchecked(dst) }
    }

    #[must_use]
    pub fn overflows(&self) -> u64 {
        self.inner.overflows.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn underflows(&self) -> u64 {
        self.inner.underflows.load(Ordering::Relaxed)
    }

    pub fn latch_error(&self) {
        self.inner.error_latched.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn has_error(&self) -> bool {
        self.inner.error_latched.load(Ordering::Acquire)
    }
}

impl<T: Copy + Default> SpscProducer<T> {
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Publish a whole block or nothing, so overflow cannot split a frame.
    pub fn try_push_slice(&mut self, items: &[T]) -> bool {
        // SAFETY: Sole `SpscProducer` taking `&mut self` guarantees exclusive `tail` ownership.
        unsafe { self.inner.try_push_slice_unchecked(items) }
    }

    /// Enqueues up to `items.len()` elements without blocking or allocating; returns pushed count.
    pub fn push_slice(&mut self, items: &[T]) -> usize {
        // SAFETY: Sole `SpscProducer` taking `&mut self` guarantees exclusive `tail` ownership.
        unsafe { self.inner.push_slice_unchecked(items) }
    }

    #[must_use]
    pub fn overflows(&self) -> u64 {
        self.inner.overflows.load(Ordering::Relaxed)
    }

    pub fn latch_error(&self) {
        self.inner.error_latched.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn has_error(&self) -> bool {
        self.inner.error_latched.load(Ordering::Acquire)
    }
}

impl<T: Copy + Default> SpscConsumer<T> {
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Dequeues up to `dst.len()` elements without blocking or allocating; returns popped count.
    pub fn pop_slice(&mut self, dst: &mut [T]) -> usize {
        // SAFETY: Sole `SpscConsumer` taking `&mut self` guarantees exclusive `head` ownership.
        unsafe { self.inner.pop_slice_unchecked(dst) }
    }

    #[must_use]
    pub fn underflows(&self) -> u64 {
        self.inner.underflows.load(Ordering::Relaxed)
    }

    pub fn latch_error(&self) {
        self.inner.error_latched.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn has_error(&self) -> bool {
        self.inner.error_latched.load(Ordering::Acquire)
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

    /// Tries to enter a real-time callback slice; returns `None` if stopping or device was lost.
    #[must_use]
    pub fn enter_callback(&self) -> Option<CallbackGuard<'_>> {
        // SeqCst establishes total order with `shutdown_and_wait` / `signal_device_loss` (Dekker pattern).
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        if !self.running.load(Ordering::SeqCst) || self.device_lost.load(Ordering::SeqCst) {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(CallbackGuard { owner: self })
    }

    pub fn signal_device_loss(&self) {
        self.device_lost.store(true, Ordering::SeqCst);
        self.running.store(false, Ordering::SeqCst);
    }

    /// Signals stop and waits up to `grace` for active callback invocations to drain.
    pub fn shutdown_and_wait(&self, grace: std::time::Duration) -> bool {
        self.running.store(false, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + grace;
        while self.in_flight.load(Ordering::SeqCst) > 0 {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }

    #[must_use]
    pub fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::SeqCst)
    }
}

pub struct CallbackGuard<'a> {
    owner: &'a StreamLifecycle,
}

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        self.owner.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

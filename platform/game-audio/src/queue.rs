//! Lock-free, bounded single-producer single-consumer (SPSC) queue for arbitrary `Send` values.
//!
//! Used to pass non-`Copy` commands (such as `Arc<SoundData>` or stream handles) from the game
//! thread to the real-time audio thread, and to pass finished resources back to the game thread
//! so that deallocation NEVER occurs inside the audio callback.
//!
//! Neither `push` nor `pop` allocates, locks, or blocks.

use std::cell::{Cell, UnsafeCell};
use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct SpscQueueInner<T> {
    slots: Box<[UnsafeCell<MaybeUninit<T>>]>,
    mask: usize,
    cap: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
}

impl<T> SpscQueueInner<T> {
    fn new(min_capacity: usize) -> Self {
        let cap = min_capacity.max(2).next_power_of_two();
        let mut slots = Vec::with_capacity(cap);
        for _ in 0..cap {
            slots.push(UnsafeCell::new(MaybeUninit::uninit()));
        }
        Self {
            slots: slots.into_boxed_slice(),
            mask: cap - 1,
            cap,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    fn len(&self) -> usize {
        let tail = self.tail.load(Ordering::Acquire);
        let head = self.head.load(Ordering::Acquire);
        tail.wrapping_sub(head)
    }
}

impl<T> Drop for SpscQueueInner<T> {
    fn drop(&mut self) {
        // Exclusive `&mut self` guarantees both producer and consumer endpoints have been dropped.
        let mut head = *self.head.get_mut();
        let tail = *self.tail.get_mut();
        while head != tail {
            let slot = &mut self.slots[head & self.mask];
            // SAFETY: Every index in `[head, tail)` was initialized by the producer and never popped.
            unsafe { slot.get_mut().assume_init_drop() };
            head = head.wrapping_add(1);
        }
    }
}

/// Exclusive producer endpoint for [`spsc_queue`]. `Send` when `T: Send`, intentionally `!Sync`.
pub struct QueueProducer<T> {
    inner: Arc<SpscQueueInner<T>>,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: At most one `QueueProducer` exists; `&mut self` serializes all producer mutations,
// and `tail` Release synchronizes with the consumer's `tail` Acquire.
unsafe impl<T: Send> Send for QueueProducer<T> {}

/// Exclusive consumer endpoint for [`spsc_queue`]. `Send` when `T: Send`, intentionally `!Sync`.
pub struct QueueConsumer<T> {
    inner: Arc<SpscQueueInner<T>>,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: At most one `QueueConsumer` exists; `&mut self` serializes all consumer mutations,
// and `head` Release synchronizes with the producer's `head` Acquire.
unsafe impl<T: Send> Send for QueueConsumer<T> {}

/// Creates a bounded, lock-free SPSC queue rounded up to a power of two (`>= 2`).
#[must_use]
pub fn spsc_queue<T>(min_capacity: usize) -> (QueueProducer<T>, QueueConsumer<T>) {
    let inner = Arc::new(SpscQueueInner::new(min_capacity));
    (
        QueueProducer {
            inner: Arc::clone(&inner),
            _not_sync: PhantomData,
        },
        QueueConsumer {
            inner,
            _not_sync: PhantomData,
        },
    )
}

impl<T> QueueProducer<T> {
    /// Fixed capacity of this queue.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inner.cap
    }

    /// Approximate number of elements currently queued.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Returns `true` if the queue currently has no elements.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Exact number of free slots currently available to push without failing.
    #[must_use]
    pub fn free_slots(&self) -> usize {
        let tail = self.inner.tail.load(Ordering::Relaxed);
        let head = self.inner.head.load(Ordering::Acquire);
        self.inner.cap.saturating_sub(tail.wrapping_sub(head))
    }

    /// Attempts to enqueue `item` without blocking or allocating.
    /// Returns `Err(item)` if the queue is full.
    pub fn try_push(&mut self, item: T) -> Result<(), T> {
        let tail = self.inner.tail.load(Ordering::Relaxed);
        let head = self.inner.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= self.inner.cap {
            return Err(item);
        }
        let slot = &self.inner.slots[tail & self.inner.mask];
        // SAFETY: Sole producer writes an unoccupied slot before publishing `tail` with Release.
        unsafe { (*slot.get()).write(item) };
        self.inner
            .tail
            .store(tail.wrapping_add(1), Ordering::Release);
        Ok(())
    }
}

impl<T> QueueConsumer<T> {
    /// Fixed capacity of this queue.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inner.cap
    }

    /// Approximate number of elements currently queued.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Returns `true` if the queue currently has no elements.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns a shared reference to the front element without removing it.
    #[must_use]
    pub fn peek(&self) -> Option<&T> {
        let head = self.inner.head.load(Ordering::Relaxed);
        let tail = self.inner.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let slot = &self.inner.slots[head & self.inner.mask];
        // SAFETY: Sole consumer holds `&self`, so `head` cannot advance while the borrow is live,
        // and `tail` Acquire guarantees the slot at `head` was fully initialized by the producer.
        Some(unsafe { (*slot.get()).assume_init_ref() })
    }

    /// Attempts to dequeue the next item without blocking or allocating.
    pub fn try_pop(&mut self) -> Option<T> {
        let head = self.inner.head.load(Ordering::Relaxed);
        let tail = self.inner.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let slot = &self.inner.slots[head & self.inner.mask];
        // SAFETY: Sole consumer reads an initialized slot published via `tail` Release.
        let item = unsafe { (*slot.get()).assume_init_read() };
        self.inner
            .head
            .store(head.wrapping_add(1), Ordering::Release);
        Some(item)
    }
}

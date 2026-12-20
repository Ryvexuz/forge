//! Deterministic jitter / reorder buffer for live-link packets keyed by a wrapping
//! `u16` sequence number.
//!
//! Incoming sequence numbers are compared with RFC 1982 serial arithmetic and
//! unwrapped into a monotonic `u64` "extended" sequence space, so a stream that
//! wraps from `65535` to `0` keeps its order. Buffered items live in a
//! [`BTreeMap`] keyed by the extended sequence, which makes iteration and output
//! order deterministic on every platform.
//!
//! The first accepted packet anchors the stream: its sequence becomes the next
//! expected sequence. [`JitterBuffer::pop_ready`] releases items strictly in
//! order. When the next expected packet is missing, [`JitterBuffer::force_advance`]
//! skips it once enough later packets are held.
//!
//! Every input is handled without panicking: ambiguous or out-of-window
//! sequences fail closed as [`PushOutcome::TooFarAhead`] or [`PushOutcome::TooLate`].

use std::collections::BTreeMap;
use std::fmt;

/// Half of the `u16` sequence space. Serial distances at or beyond this are
/// ambiguous under RFC 1982 and never order two sequences.
pub const SERIAL_HALF: u16 = 0x8000;

/// Largest allowed [`JitterConfig::capacity`]. Every buffered item must lie
/// within half the sequence space of the next expected sequence, so a larger
/// buffer could never be filled.
pub const MAX_CAPACITY: usize = SERIAL_HALF as usize;

/// Returns `true` when `a` precedes `b` under RFC 1982 serial arithmetic on `u16`.
///
/// `a < b` holds when the forward distance `b - a` (mod 2^16) lies in
/// `1..32768`. Equal values and values exactly 32768 apart are unordered, so
/// both `seq_less(a, b)` and `seq_less(b, a)` are `false` for them.
pub fn seq_less(a: u16, b: u16) -> bool {
    let forward = b.wrapping_sub(a);
    forward != 0 && forward < SERIAL_HALF
}

/// Configuration for a [`JitterBuffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JitterConfig {
    /// Maximum number of out-of-order items held at once (`1..=32768`).
    pub capacity: usize,
    /// Number of later packets that must be buffered before a missing
    /// sequence may be skipped by [`JitterBuffer::force_advance`] (`>= 1`).
    pub max_hold: u16,
}

/// Configuration validation failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JitterError {
    /// `capacity` was zero.
    ZeroCapacity,
    /// `capacity` exceeded [`MAX_CAPACITY`].
    CapacityTooLarge,
    /// `max_hold` was zero.
    ZeroHold,
}

impl fmt::Display for JitterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroCapacity => write!(f, "jitter buffer capacity must be at least 1"),
            Self::CapacityTooLarge => {
                write!(f, "jitter buffer capacity must not exceed {MAX_CAPACITY}")
            }
            Self::ZeroHold => write!(f, "jitter buffer max_hold must be at least 1"),
        }
    }
}

impl std::error::Error for JitterError {}

/// Result of [`JitterBuffer::push`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    /// The item was buffered.
    Accepted,
    /// An item with the same sequence is already buffered; the new one was dropped.
    Duplicate,
    /// The sequence precedes the next expected sequence (already popped or skipped).
    TooLate,
    /// The sequence is 32768 or more ahead, or the buffer is full; the item was
    /// dropped and nothing already buffered was evicted.
    TooFarAhead,
}

/// Running counters. `accepted + duplicates + late + dropped_ahead` always
/// equals the number of [`JitterBuffer::push`] calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JitterStats {
    /// Pushes that returned [`PushOutcome::Accepted`].
    pub accepted: u64,
    /// Pushes that returned [`PushOutcome::Duplicate`].
    pub duplicates: u64,
    /// Pushes that returned [`PushOutcome::TooLate`].
    pub late: u64,
    /// Pushes that returned [`PushOutcome::TooFarAhead`].
    pub dropped_ahead: u64,
    /// Missing sequences skipped by [`JitterBuffer::force_advance`].
    pub gaps_skipped: u64,
}

impl JitterStats {
    /// Sum of all push outcome counters (equals the total number of pushes).
    pub fn total_pushes(&self) -> u64 {
        self.accepted
            .saturating_add(self.duplicates)
            .saturating_add(self.late)
            .saturating_add(self.dropped_ahead)
    }
}

/// Bounded reorder buffer that releases items in sequence order.
#[derive(Debug, Clone)]
pub struct JitterBuffer<T> {
    config: JitterConfig,
    /// Extended sequence of the next item to release; `None` until the first push.
    next_ext: Option<u64>,
    items: BTreeMap<u64, T>,
    stats: JitterStats,
}

impl<T> JitterBuffer<T> {
    /// Creates an empty buffer after validating `config`.
    pub fn new(config: JitterConfig) -> Result<Self, JitterError> {
        if config.capacity == 0 {
            return Err(JitterError::ZeroCapacity);
        }
        if config.capacity > MAX_CAPACITY {
            return Err(JitterError::CapacityTooLarge);
        }
        if config.max_hold == 0 {
            return Err(JitterError::ZeroHold);
        }
        Ok(Self {
            config,
            next_ext: None,
            items: BTreeMap::new(),
            stats: JitterStats::default(),
        })
    }

    /// The validated configuration.
    pub fn config(&self) -> JitterConfig {
        self.config
    }

    /// Offers a packet. The first push anchors the stream at `seq`.
    pub fn push(&mut self, seq: u16, item: T) -> PushOutcome {
        let outcome = self.classify_and_insert(seq, item);
        let counter = match outcome {
            PushOutcome::Accepted => &mut self.stats.accepted,
            PushOutcome::Duplicate => &mut self.stats.duplicates,
            PushOutcome::TooLate => &mut self.stats.late,
            PushOutcome::TooFarAhead => &mut self.stats.dropped_ahead,
        };
        *counter = counter.saturating_add(1);
        outcome
    }

    fn classify_and_insert(&mut self, seq: u16, item: T) -> PushOutcome {
        let next = match self.next_ext {
            Some(next) => next,
            None => {
                let anchor = u64::from(seq);
                self.next_ext = Some(anchor);
                anchor
            }
        };
        // Truncation to the low 16 bits is the wire sequence of `next`.
        let next_wire = (next & 0xFFFF) as u16;
        let forward = seq.wrapping_sub(next_wire);
        if forward > SERIAL_HALF {
            // Behind `next` by less than half the space: already popped or skipped.
            return PushOutcome::TooLate;
        }
        if forward == SERIAL_HALF {
            // Exactly half the space away is unordered; fail closed.
            return PushOutcome::TooFarAhead;
        }
        let Some(ext) = next.checked_add(u64::from(forward)) else {
            return PushOutcome::TooFarAhead;
        };
        if self.items.contains_key(&ext) {
            return PushOutcome::Duplicate;
        }
        if self.items.len() >= self.config.capacity {
            return PushOutcome::TooFarAhead;
        }
        self.items.insert(ext, item);
        PushOutcome::Accepted
    }

    /// Releases the next expected item if it is buffered. Items are only ever
    /// released in order; a gap blocks until it is filled or skipped.
    pub fn pop_ready(&mut self) -> Option<(u16, T)> {
        let next = self.next_ext?;
        let item = self.items.remove(&next)?;
        self.next_ext = Some(next.saturating_add(1));
        Some(((next & 0xFFFF) as u16, item))
    }

    /// Skips the missing next expected sequence once at least `max_hold`
    /// later packets are buffered (or the buffer is full, whichever comes
    /// first, so a buffer with `capacity < max_hold` cannot stall forever).
    ///
    /// Returns the skipped sequence, or `None` when nothing was skipped: the
    /// stream is not anchored yet, the next expected item is present (pop it
    /// instead), or too few later packets are held.
    pub fn force_advance(&mut self) -> Option<u16> {
        let next = self.next_ext?;
        if self.items.contains_key(&next) {
            return None;
        }
        let threshold = usize::from(self.config.max_hold).min(self.config.capacity);
        if self.items.len() < threshold {
            return None;
        }
        self.next_ext = Some(next.saturating_add(1));
        self.stats.gaps_skipped = self.stats.gaps_skipped.saturating_add(1);
        Some((next & 0xFFFF) as u16)
    }

    /// The next sequence [`Self::pop_ready`] will release, or `None` before the
    /// first push.
    pub fn next_expected(&self) -> Option<u16> {
        self.next_ext.map(|next| (next & 0xFFFF) as u16)
    }

    /// Number of buffered items.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// `true` when no items are buffered.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Counters accumulated since creation.
    pub fn stats(&self) -> JitterStats {
        self.stats
    }
}

//! Log-linear latency histogram with bounded relative error.
//!
//! Values below `2^b` (where `b` is `sub_bucket_bits`) get one exact bucket
//! each. Every octave `[2^e, 2^(e+1))` with `e >= b` is split into `2^b`
//! equal-width sub-buckets of width `2^(e-b)`, so a bucket `[lo, hi]` always
//! satisfies `(hi - lo) / max(lo, 1) <= 2^-b`.
//!
//! Bucket indices are contiguous: `bucket_index(v) = v` for `v < 2^(b+1)`,
//! and in general `(e - b) * 2^b + (v >> (e - b))`. Indices are a pure
//! function of the value and `b`, so two histograms with the same
//! `sub_bucket_bits` and `max_value` have identical layouts and can merge.
//!
//! Every fallible operation fails closed with a [`HistError`]; nothing here
//! panics on bad input and counts saturate instead of overflowing.

use std::fmt;

/// Smallest accepted `sub_bucket_bits`.
pub const MIN_SUB_BUCKET_BITS: u8 = 1;
/// Largest accepted `sub_bucket_bits`.
pub const MAX_SUB_BUCKET_BITS: u8 = 10;

/// Errors from building, filling, querying or merging a [`LogHistogram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistError {
    /// `sub_bucket_bits` was outside `1..=10`.
    BadPrecision,
    /// `max_value` was zero.
    ZeroMax,
    /// A recorded value exceeded the histogram's `max_value`.
    ValueOutOfRange {
        /// The rejected value.
        value: u64,
        /// The histogram's `max_value`.
        max: u64,
    },
    /// A merge source had a different `sub_bucket_bits` or `max_value`.
    PrecisionMismatch,
    /// A quantile was NaN or outside `[0, 1]`.
    BadQuantile,
    /// A quantile was requested from a histogram with no recorded values.
    Empty,
}

impl fmt::Display for HistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::BadPrecision => write!(
                f,
                "sub_bucket_bits must be in {MIN_SUB_BUCKET_BITS}..={MAX_SUB_BUCKET_BITS}"
            ),
            Self::ZeroMax => f.write_str("max_value must be greater than zero"),
            Self::ValueOutOfRange { value, max } => {
                write!(f, "value {value} exceeds histogram max {max}")
            }
            Self::PrecisionMismatch => {
                f.write_str("histograms differ in sub_bucket_bits or max_value")
            }
            Self::BadQuantile => f.write_str("quantile must be a number in [0, 1]"),
            Self::Empty => f.write_str("histogram has no recorded values"),
        }
    }
}

impl std::error::Error for HistError {}

/// Summary statistics of a non-empty [`LogHistogram`].
///
/// `min` and `max` are exact. `mean` is estimated from bucket midpoints
/// (clamped to the exact `min..=max`), so its relative error is bounded by
/// the histogram precision. The percentiles follow [`LogHistogram::quantile`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    /// Number of recorded values (saturating).
    pub count: u64,
    /// Smallest recorded value.
    pub min: u64,
    /// Largest recorded value.
    pub max: u64,
    /// Estimated mean.
    pub mean: f64,
    /// 50th percentile.
    pub p50: u64,
    /// 90th percentile.
    pub p90: u64,
    /// 99th percentile.
    pub p99: u64,
    /// 99.9th percentile.
    pub p999: u64,
}

/// Log-linear histogram over `0..=max_value`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogHistogram {
    sub_bucket_bits: u8,
    max_value: u64,
    counts: Vec<u64>,
    total: u64,
    min: u64,
    max: u64,
}

/// Bucket index of `v` for precision `bits` (`bits` already validated).
fn index_for(bits: u8, v: u64) -> usize {
    let bits = u32::from(bits);
    let sub = 1u64 << bits;
    if v < sub {
        return v as usize;
    }
    // v >= 2^bits > 0, so leading_zeros <= 63 - bits.
    let exponent = 63 - v.leading_zeros();
    let shift = exponent - bits;
    // (v >> shift) is in [2^bits, 2^(bits+1)); shift <= 63 - bits.
    (u64::from(shift) * sub + (v >> shift)) as usize
}

/// Inclusive bounds of bucket `idx` for precision `bits`, or `None` when
/// the index lies beyond the representable `u64` range.
fn bounds_for(bits: u8, idx: usize) -> Option<(u64, u64)> {
    let bits = u32::from(bits);
    let sub = 1u64 << bits;
    let idx = u64::try_from(idx).ok()?;
    if idx < 2 * sub {
        return Some((idx, idx));
    }
    let shift = idx / sub - 1;
    let mantissa = idx - shift * sub; // in [sub, 2 * sub)
    if shift > u64::from(63 - bits) {
        return None;
    }
    let shift = shift as u32;
    let lo = mantissa << shift;
    let hi = lo + ((1u64 << shift) - 1);
    Some((lo, hi))
}

impl LogHistogram {
    /// Builds an empty histogram covering `0..=max_value` whose buckets have
    /// relative width at most `2^-sub_bucket_bits`.
    pub fn new(sub_bucket_bits: u8, max_value: u64) -> Result<Self, HistError> {
        if !(MIN_SUB_BUCKET_BITS..=MAX_SUB_BUCKET_BITS).contains(&sub_bucket_bits) {
            return Err(HistError::BadPrecision);
        }
        if max_value == 0 {
            return Err(HistError::ZeroMax);
        }
        let len = index_for(sub_bucket_bits, max_value) + 1;
        Ok(Self {
            sub_bucket_bits,
            max_value,
            counts: vec![0; len],
            total: 0,
            min: u64::MAX,
            max: 0,
        })
    }

    /// Precision in bits.
    pub fn sub_bucket_bits(&self) -> u8 {
        self.sub_bucket_bits
    }

    /// Largest recordable value.
    pub fn max_value(&self) -> u64 {
        self.max_value
    }

    /// Number of buckets covering `0..=max_value`.
    pub fn bucket_count(&self) -> usize {
        self.counts.len()
    }

    /// Per-bucket counts, indexed by [`Self::bucket_index`].
    pub fn counts(&self) -> &[u64] {
        &self.counts
    }

    /// Total recorded values (saturating).
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Whether nothing has been recorded.
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// Smallest recorded value, or `None` when empty.
    pub fn min(&self) -> Option<u64> {
        (!self.is_empty()).then_some(self.min)
    }

    /// Largest recorded value, or `None` when empty.
    pub fn max(&self) -> Option<u64> {
        (!self.is_empty()).then_some(self.max)
    }

    /// Records one occurrence of `v`.
    pub fn record(&mut self, v: u64) -> Result<(), HistError> {
        self.record_n(v, 1)
    }

    /// Records `n` occurrences of `v`. `n == 0` validates `v` and changes
    /// nothing. Counts saturate at `u64::MAX`.
    pub fn record_n(&mut self, v: u64, n: u64) -> Result<(), HistError> {
        if v > self.max_value {
            return Err(HistError::ValueOutOfRange {
                value: v,
                max: self.max_value,
            });
        }
        if n == 0 {
            return Ok(());
        }
        let idx = self.bucket_index(v);
        let slot = self.counts.get_mut(idx).ok_or(HistError::ValueOutOfRange {
            value: v,
            max: self.max_value,
        })?;
        *slot = slot.saturating_add(n);
        self.total = self.total.saturating_add(n);
        self.min = self.min.min(v);
        self.max = self.max.max(v);
        Ok(())
    }

    /// Bucket index of `v`. Defined for every `u64`; indices at or beyond
    /// [`Self::bucket_count`] belong to values above `max_value`.
    pub fn bucket_index(&self, v: u64) -> usize {
        index_for(self.sub_bucket_bits, v)
    }

    /// Inclusive `(lo, hi)` value range of bucket `idx`. Indices past the
    /// `u64` range return `(u64::MAX, u64::MAX)`.
    pub fn bucket_bounds(&self, idx: usize) -> (u64, u64) {
        bounds_for(self.sub_bucket_bits, idx).unwrap_or((u64::MAX, u64::MAX))
    }

    /// Value at quantile `q` in `[0, 1]`: the upper bound of the bucket
    /// holding the `ceil(q * total)`-th smallest value (at least the first),
    /// clamped to the largest recorded value. `q = 1` therefore returns the
    /// exact maximum, and `q = 0` the minimum's bucket.
    pub fn quantile(&self, q: f64) -> Result<u64, HistError> {
        if !(0.0..=1.0).contains(&q) {
            return Err(HistError::BadQuantile);
        }
        if self.is_empty() {
            return Err(HistError::Empty);
        }
        if q == 1.0 {
            // Answer `q = 1` before any `f64` math: above 2^53 `total as f64`
            // can round below `total`, so the computed rank would miss the
            // last-ranked value.
            return Ok(self.max);
        }
        // `target` is finite and non-negative but only approximates
        // `q * total`: above 2^53 `total as f64` rounds, possibly above
        // `total`. The cast saturates and the clamp restores `[1, total]`.
        let target = (q * self.total as f64).ceil();
        let rank = (target as u64).clamp(1, self.total);
        if rank == self.total {
            // The last-ranked value is the exact maximum. Answering directly
            // also keeps `q = 1` correct once bucket counts have saturated.
            return Ok(self.max);
        }
        let mut seen = 0u64;
        for (idx, &c) in self.counts.iter().enumerate() {
            if c == 0 {
                continue;
            }
            seen = seen.saturating_add(c);
            if seen >= rank {
                let (_, hi) = self.bucket_bounds(idx);
                return Ok(hi.min(self.max));
            }
        }
        Ok(self.max)
    }

    /// Adds every count of `other` into `self`. Both must share
    /// `sub_bucket_bits` and `max_value`.
    pub fn merge(&mut self, other: &LogHistogram) -> Result<(), HistError> {
        if self.sub_bucket_bits != other.sub_bucket_bits
            || self.max_value != other.max_value
            || self.counts.len() != other.counts.len()
        {
            return Err(HistError::PrecisionMismatch);
        }
        if other.is_empty() {
            return Ok(());
        }
        for (dst, &src) in self.counts.iter_mut().zip(&other.counts) {
            *dst = dst.saturating_add(src);
        }
        self.total = self.total.saturating_add(other.total);
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
        Ok(())
    }

    /// Count, exact min/max, estimated mean and p50/p90/p99/p99.9, or `None`
    /// when nothing has been recorded.
    pub fn summary(&self) -> Option<Summary> {
        if self.is_empty() {
            return None;
        }
        let mut weighted = 0.0f64;
        for (lo, hi, c) in self.iter_nonzero() {
            let lo = lo.max(self.min);
            let hi = hi.min(self.max);
            let mid = lo as f64 + (hi - lo) as f64 / 2.0;
            weighted += mid * c as f64;
        }
        let mean = (weighted / self.total as f64).clamp(self.min as f64, self.max as f64);
        Some(Summary {
            count: self.total,
            min: self.min,
            max: self.max,
            mean,
            p50: self.quantile(0.5).ok()?,
            p90: self.quantile(0.9).ok()?,
            p99: self.quantile(0.99).ok()?,
            p999: self.quantile(0.999).ok()?,
        })
    }

    /// Non-empty buckets as `(lo, hi, count)` in ascending value order.
    pub fn iter_nonzero(&self) -> impl Iterator<Item = (u64, u64, u64)> + '_ {
        self.counts
            .iter()
            .enumerate()
            .filter(|&(_, &c)| c != 0)
            .map(|(idx, &c)| {
                let (lo, hi) = self.bucket_bounds(idx);
                (lo, hi, c)
            })
    }
}

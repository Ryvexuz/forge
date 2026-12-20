//! Character n-gram multiset profiles and similarity metrics (Dice, Jaccard, Cosine).
//!
//! Profiles operate on Unicode scalar values (`char`), never byte slices, and store
//! counts in a [`BTreeMap`] for deterministic iteration across platforms. Case is
//! preserved; normalization is the caller's responsibility.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

/// Maximum supported n-gram length in Unicode scalar values.
pub const MAX_N: usize = 16;

/// Start-of-text sentinel marker prepended `n - 1` times when padding is enabled.
const START_PAD: char = '\u{0002}';

/// End-of-text sentinel marker appended `n - 1` times when padding is enabled.
const END_PAD: char = '\u{0003}';

/// Errors returned when constructing an [`NgramProfile`] or computing string similarity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NgramError {
    /// The requested n-gram length `n` was zero.
    ZeroN,
    /// The requested n-gram length `n` exceeded [`MAX_N`].
    NTooLarge {
        /// The requested n-gram length.
        n: usize,
        /// The maximum supported n-gram length ([`MAX_N`]).
        max: usize,
    },
    /// A gram count or total gram count overflowed `u32`.
    CountOverflow,
}

impl fmt::Display for NgramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NgramError::ZeroN => write!(f, "n-gram size must be at least 1"),
            NgramError::NTooLarge { n, max } => {
                write!(f, "n-gram size {n} exceeds maximum allowed size {max}")
            }
            NgramError::CountOverflow => write!(f, "n-gram count overflowed u32"),
        }
    }
}

impl std::error::Error for NgramError {}

/// A deterministic multiset profile of character n-grams over Unicode scalar values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NgramProfile {
    n: usize,
    grams: BTreeMap<String, u32>,
    total: u32,
}

impl NgramProfile {
    /// Builds an n-gram profile from `text` over Unicode scalar values (`char`).
    ///
    /// When `pad` is `true`, `n - 1` `U+0002` markers are prepended and `n - 1`
    /// `U+0003` markers are appended before extracting sliding windows of length `n`.
    /// When `pad` is `false` and `text` has fewer than `n` characters, an empty
    /// profile is returned rather than an error.
    ///
    /// # Errors
    ///
    /// Returns [`NgramError::ZeroN`] if `n == 0`, [`NgramError::NTooLarge`] if
    /// `n > MAX_N`, or [`NgramError::CountOverflow`] if any count overflows `u32`.
    pub fn new(text: &str, n: usize, pad: bool) -> Result<Self, NgramError> {
        if n == 0 {
            return Err(NgramError::ZeroN);
        }
        if n > MAX_N {
            return Err(NgramError::NTooLarge { n, max: MAX_N });
        }

        let mut chars: Vec<char> = Vec::new();
        if pad {
            chars.extend(std::iter::repeat_n(START_PAD, n - 1));
        }
        chars.extend(text.chars());
        if pad {
            chars.extend(std::iter::repeat_n(END_PAD, n - 1));
        }

        let mut grams: BTreeMap<String, u32> = BTreeMap::new();
        let mut total: u32 = 0;

        if chars.len() >= n {
            for window in chars.windows(n) {
                let mut gram = String::new();
                for &ch in window {
                    gram.push(ch);
                }
                let entry = grams.entry(gram).or_insert(0);
                *entry = entry.checked_add(1).ok_or(NgramError::CountOverflow)?;
                total = total.checked_add(1).ok_or(NgramError::CountOverflow)?;
            }
        }

        Ok(Self { n, grams, total })
    }

    /// Returns the n-gram length `n` used to construct this profile.
    #[must_use]
    pub fn n(&self) -> usize {
        self.n
    }

    /// Returns the number of distinct n-grams in this profile.
    #[must_use]
    pub fn len(&self) -> usize {
        self.grams.len()
    }

    /// Returns `true` if this profile contains no n-grams.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.grams.is_empty()
    }

    /// Returns the total number of n-gram occurrences (including duplicates).
    #[must_use]
    pub fn total(&self) -> u32 {
        self.total
    }

    /// Returns the occurrence count of `gram`, or `0` if absent.
    #[must_use]
    pub fn count(&self, gram: &str) -> u32 {
        self.grams.get(gram).copied().unwrap_or(0)
    }

    /// Iterates over `(gram, count)` pairs in sorted lexicographical order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, u32)> {
        self.grams.iter().map(|(k, &v)| (k.as_str(), v))
    }
}

/// Computes `(sum_min, sum_max)` over two sorted multiset profiles.
fn multiset_min_max(a: &NgramProfile, b: &NgramProfile) -> (u64, u64) {
    let mut ia = a.grams.iter().peekable();
    let mut ib = b.grams.iter().peekable();
    let mut sum_min: u64 = 0;
    let mut sum_max: u64 = 0;

    while let (Some(&(ka, &ca)), Some(&(kb, &cb))) = (ia.peek(), ib.peek()) {
        match ka.cmp(kb) {
            Ordering::Less => {
                sum_max += u64::from(ca);
                ia.next();
            }
            Ordering::Greater => {
                sum_max += u64::from(cb);
                ib.next();
            }
            Ordering::Equal => {
                sum_min += u64::from(ca.min(cb));
                sum_max += u64::from(ca.max(cb));
                ia.next();
                ib.next();
            }
        }
    }
    for (_, &ca) in ia {
        sum_max += u64::from(ca);
    }
    for (_, &cb) in ib {
        sum_max += u64::from(cb);
    }

    (sum_min, sum_max)
}

/// Computes the multiset Sørensen–Dice similarity: `2 * Σmin(a, b) / (|a| + |b|)`.
///
/// Conventions:
/// - Profiles with different `n` return `0.0` (including when both are empty).
/// - Two empty profiles with the same `n` return `1.0`.
/// - One empty and one non-empty profile return `0.0`.
/// - Results are clamped to `[0.0, 1.0]`.
#[must_use]
pub fn dice(a: &NgramProfile, b: &NgramProfile) -> f64 {
    if a.n != b.n {
        return 0.0;
    }
    if a.total == 0 && b.total == 0 {
        return 1.0;
    }
    if a.total == 0 || b.total == 0 {
        return 0.0;
    }

    let (sum_min, _) = multiset_min_max(a, b);
    let denom = u64::from(a.total) + u64::from(b.total);
    ((2.0 * (sum_min as f64)) / (denom as f64)).clamp(0.0, 1.0)
}

/// Computes the multiset Jaccard similarity: `Σmin(a, b) / Σmax(a, b)`.
///
/// Conventions:
/// - Profiles with different `n` return `0.0` (including when both are empty).
/// - Two empty profiles with the same `n` return `1.0`.
/// - One empty and one non-empty profile return `0.0`.
/// - Results are clamped to `[0.0, 1.0]`.
#[must_use]
pub fn jaccard(a: &NgramProfile, b: &NgramProfile) -> f64 {
    if a.n != b.n {
        return 0.0;
    }
    if a.total == 0 && b.total == 0 {
        return 1.0;
    }
    if a.total == 0 || b.total == 0 {
        return 0.0;
    }

    let (sum_min, sum_max) = multiset_min_max(a, b);
    if sum_max == 0 {
        return 0.0;
    }
    ((sum_min as f64) / (sum_max as f64)).clamp(0.0, 1.0)
}

/// Computes the cosine similarity between the n-gram count vectors of `a` and `b`.
///
/// Conventions:
/// - Profiles with different `n` return `0.0` (including when both are empty).
/// - Two empty profiles with the same `n` return `1.0`.
/// - One empty and one non-empty profile return `0.0`.
/// - Results are clamped to `[0.0, 1.0]`.
#[must_use]
pub fn cosine(a: &NgramProfile, b: &NgramProfile) -> f64 {
    if a.n != b.n {
        return 0.0;
    }
    if a.total == 0 && b.total == 0 {
        return 1.0;
    }
    if a.total == 0 || b.total == 0 {
        return 0.0;
    }

    let mut ia = a.grams.iter().peekable();
    let mut ib = b.grams.iter().peekable();
    let mut dot: u128 = 0;
    let mut norm_a_sq: u128 = 0;
    let mut norm_b_sq: u128 = 0;

    while let (Some(&(ka, &ca)), Some(&(kb, &cb))) = (ia.peek(), ib.peek()) {
        match ka.cmp(kb) {
            Ordering::Less => {
                let va = u128::from(ca);
                norm_a_sq += va * va;
                ia.next();
            }
            Ordering::Greater => {
                let vb = u128::from(cb);
                norm_b_sq += vb * vb;
                ib.next();
            }
            Ordering::Equal => {
                let va = u128::from(ca);
                let vb = u128::from(cb);
                dot += va * vb;
                norm_a_sq += va * va;
                norm_b_sq += vb * vb;
                ia.next();
                ib.next();
            }
        }
    }
    for (_, &ca) in ia {
        let va = u128::from(ca);
        norm_a_sq += va * va;
    }
    for (_, &cb) in ib {
        let vb = u128::from(cb);
        norm_b_sq += vb * vb;
    }

    let denom = (norm_a_sq as f64).sqrt() * (norm_b_sq as f64).sqrt();
    if denom == 0.0 || !denom.is_finite() {
        return 0.0;
    }
    ((dot as f64) / denom).clamp(0.0, 1.0)
}

/// Convenience function computing padded `n`-gram Dice similarity between two strings.
///
/// # Errors
///
/// Propagates any [`NgramError`] returned when constructing either profile.
pub fn similarity_str(a: &str, b: &str, n: usize) -> Result<f64, NgramError> {
    let pa = NgramProfile::new(a, n, true)?;
    let pb = NgramProfile::new(b, n, true)?;
    Ok(dice(&pa, &pb))
}

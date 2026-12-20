//! Suffix array with Kasai LCP for exact substring queries over byte text.
//!
//! The suffix array is built by prefix doubling (`O(n log^2 n)`): each round
//! sorts suffix start positions by the rank pair `(rank[i], rank[i + k])` and
//! re-ranks, doubling `k` until every rank is distinct. Because the final
//! order is a strict total order on suffixes, the result is deterministic
//! regardless of sort stability. The LCP array is computed with Kasai's
//! algorithm in `O(n)`. All auxiliary storage is `O(n)`.

use std::cmp::Ordering;
use std::fmt;

/// Longest text accepted by [`SuffixArray::build`]; positions and ranks must
/// fit in `u32` with one value left over for the end-of-text sentinel.
pub const MAX_TEXT_LEN: usize = u32::MAX as usize - 1;

/// Errors returned when building a [`SuffixArray`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuffixArrayError {
    /// The input text was empty.
    Empty,
    /// The input text exceeded [`MAX_TEXT_LEN`].
    TooLong { len: usize, max: usize },
}

impl fmt::Display for SuffixArrayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("suffix array text is empty"),
            Self::TooLong { len, max } => {
                write!(f, "suffix array text length {len} exceeds maximum {max}")
            }
        }
    }
}

impl std::error::Error for SuffixArrayError {}

/// Validates a text length for [`SuffixArray::build`] without needing the text.
pub fn check_len(len: usize) -> Result<(), SuffixArrayError> {
    if len == 0 {
        Err(SuffixArrayError::Empty)
    } else if len > MAX_TEXT_LEN {
        Err(SuffixArrayError::TooLong {
            len,
            max: MAX_TEXT_LEN,
        })
    } else {
        Ok(())
    }
}

/// Suffix array plus LCP array over an owned copy of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuffixArray {
    text: Vec<u8>,
    sa: Vec<u32>,
    lcp: Vec<u32>,
}

impl SuffixArray {
    /// Builds the suffix array and LCP array for `text`.
    pub fn build(text: &[u8]) -> Result<Self, SuffixArrayError> {
        check_len(text.len())?;
        let sa = build_sa(text);
        let lcp = kasai(text, &sa);
        Ok(Self {
            text: text.to_vec(),
            sa,
            lcp,
        })
    }

    /// The indexed text.
    pub fn text(&self) -> &[u8] {
        &self.text
    }

    /// Suffix start positions in lexicographic order of their suffixes.
    pub fn sa(&self) -> &[u32] {
        &self.sa
    }

    /// `lcp[0] == 0` and `lcp[i]` is the longest common prefix length of the
    /// suffixes starting at `sa[i - 1]` and `sa[i]`.
    pub fn lcp(&self) -> &[u32] {
        &self.lcp
    }

    /// Text length (always at least 1).
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// Always `false`: empty text is rejected by [`SuffixArray::build`].
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Half-open range of suffix-array indices whose suffixes start with
    /// `pattern`. Empty for an empty or over-long pattern.
    fn range(&self, pattern: &[u8]) -> (usize, usize) {
        if pattern.is_empty() || pattern.len() > self.text.len() {
            return (0, 0);
        }
        let lo = self
            .sa
            .partition_point(|&p| self.suffix(p).cmp(pattern) == Ordering::Less);
        let hi = lo
            + self.sa[lo..].partition_point(|&p| {
                let s = self.suffix(p);
                let prefix = &s[..s.len().min(pattern.len())];
                prefix.cmp(pattern) != Ordering::Greater
            });
        (lo, hi)
    }

    fn suffix(&self, pos: u32) -> &[u8] {
        self.text.get(pos as usize..).unwrap_or(&[])
    }

    /// All start positions of `pattern` (overlaps included), ascending.
    /// An empty pattern matches nothing.
    pub fn find_all(&self, pattern: &[u8]) -> Vec<u32> {
        let (lo, hi) = self.range(pattern);
        let mut out = self.sa[lo..hi].to_vec();
        out.sort_unstable();
        out
    }

    /// Number of occurrences of `pattern` (overlaps included).
    pub fn count(&self, pattern: &[u8]) -> usize {
        let (lo, hi) = self.range(pattern);
        hi - lo
    }

    /// Whether `pattern` occurs at least once. An empty pattern returns `false`.
    pub fn contains(&self, pattern: &[u8]) -> bool {
        self.count(pattern) > 0
    }

    /// Longest substring occurring at least twice, as `(start, len)`.
    /// Among equally long repeats the smallest start wins. `None` if no byte
    /// sequence repeats.
    pub fn longest_repeated_substring(&self) -> Option<(u32, u32)> {
        let best = self.lcp.iter().copied().max().unwrap_or(0);
        if best == 0 {
            return None;
        }
        // Since `best` is the maximum, a position starts a repeat of length
        // `best` exactly when it borders an LCP entry equal to `best`.
        let start = self
            .lcp
            .iter()
            .enumerate()
            .skip(1)
            .filter(|&(_, &l)| l == best)
            .map(|(i, _)| self.sa[i - 1].min(self.sa[i]))
            .min()?;
        Some((start, best))
    }

    /// Number of distinct non-empty substrings: `n(n+1)/2 - sum(lcp)`.
    pub fn distinct_substring_count(&self) -> u64 {
        let n = self.text.len() as u64;
        let total = n * (n + 1) / 2;
        let shared: u64 = self.lcp.iter().map(|&l| u64::from(l)).sum();
        total - shared
    }
}

/// Prefix-doubling suffix array construction. `text` is non-empty and its
/// length is at most [`MAX_TEXT_LEN`].
fn build_sa(text: &[u8]) -> Vec<u32> {
    let n = text.len();
    // Ranks are 1-based so 0 can mark "past the end" (sorts first).
    let mut rank: Vec<u32> = text.iter().map(|&b| u32::from(b) + 1).collect();
    let mut sa: Vec<u32> = (0..n as u32).collect();
    let mut next = vec![0u32; n];
    let mut k = 1usize;
    loop {
        let key = |i: u32| -> (u32, u32) {
            let i = i as usize;
            let second = rank.get(i + k).copied().unwrap_or(0);
            (rank[i], second)
        };
        sa.sort_unstable_by_key(|&i| key(i));
        let mut r = 1u32;
        next[sa[0] as usize] = r;
        for w in 1..n {
            if key(sa[w - 1]) != key(sa[w]) {
                r += 1;
            }
            next[sa[w] as usize] = r;
        }
        std::mem::swap(&mut rank, &mut next);
        if r as usize == n || k >= n {
            break;
        }
        k = k.saturating_mul(2);
    }
    sa
}

/// Kasai's linear-time LCP construction.
fn kasai(text: &[u8], sa: &[u32]) -> Vec<u32> {
    let n = text.len();
    let mut rank = vec![0u32; n];
    for (i, &p) in sa.iter().enumerate() {
        rank[p as usize] = i as u32;
    }
    let mut lcp = vec![0u32; n];
    let mut h = 0usize;
    for p in 0..n {
        let r = rank[p] as usize;
        if r == 0 {
            h = 0;
            continue;
        }
        let q = sa[r - 1] as usize;
        while p + h < n && q + h < n && text[p + h] == text[q + h] {
            h += 1;
        }
        lcp[r] = h as u32;
        h = h.saturating_sub(1);
    }
    lcp
}

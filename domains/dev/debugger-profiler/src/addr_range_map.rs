//! Sorted, non-overlapping address-range map for symbol lookup.
//!
//! An [`AddrRangeMap`] maps half-open address ranges `[start, end)` to values,
//! for example function symbols in a loaded module. Entries are kept strictly
//! sorted by `start` and pairwise disjoint, so a point lookup is a binary
//! search (`O(log n)`). Adjacent ranges (`end == next.start`) are allowed.
//!
//! Validation fails closed: an empty range (`start == end`), an inverted range
//! (`start > end`) and any overlap with an existing entry are errors, and a
//! failed insert leaves the map unchanged. Ranges may end at `u64::MAX`; no
//! operation overflows or panics.

use std::fmt;

/// Errors from building or inserting into an [`AddrRangeMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RangeError {
    /// The range is empty (`start == end`).
    Empty {
        /// Start (and end) of the rejected range.
        start: u64,
    },
    /// The range intersects an entry already in the map.
    Overlap {
        /// Start of the existing entry.
        existing_start: u64,
        /// End of the existing entry.
        existing_end: u64,
        /// Start of the rejected range.
        start: u64,
        /// End of the rejected range.
        end: u64,
    },
    /// The range is inverted (`start > end`).
    Inverted {
        /// Start of the rejected range.
        start: u64,
        /// End of the rejected range.
        end: u64,
    },
}

impl fmt::Display for RangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Empty { start } => write!(f, "empty address range at {start:#x}"),
            Self::Overlap {
                existing_start,
                existing_end,
                start,
                end,
            } => write!(
                f,
                "address range [{start:#x}, {end:#x}) overlaps existing \
                 [{existing_start:#x}, {existing_end:#x})"
            ),
            Self::Inverted { start, end } => {
                write!(f, "inverted address range [{start:#x}, {end:#x})")
            }
        }
    }
}

impl std::error::Error for RangeError {}

fn validate(start: u64, end: u64) -> Result<(), RangeError> {
    if start == end {
        Err(RangeError::Empty { start })
    } else if start > end {
        Err(RangeError::Inverted { start, end })
    } else {
        Ok(())
    }
}

/// Map from disjoint half-open address ranges `[start, end)` to values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddrRangeMap<T> {
    /// Strictly sorted by start, pairwise disjoint, every range non-empty.
    entries: Vec<(u64, u64, T)>,
}

impl<T> Default for AddrRangeMap<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> AddrRangeMap<T> {
    /// Creates an empty map.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Builds a map from ranges in any order.
    ///
    /// The ranges are sorted by start and then validated: every range must be
    /// non-empty and non-inverted, and no two may overlap.
    pub fn from_unsorted(mut v: Vec<(u64, u64, T)>) -> Result<Self, RangeError> {
        v.sort_by_key(|e| (e.0, e.1));
        for &(start, end, _) in &v {
            validate(start, end)?;
        }
        for pair in v.windows(2) {
            let (a_start, a_end, _) = &pair[0];
            let (b_start, b_end, _) = &pair[1];
            if *b_start < *a_end {
                return Err(RangeError::Overlap {
                    existing_start: *a_start,
                    existing_end: *a_end,
                    start: *b_start,
                    end: *b_end,
                });
            }
        }
        Ok(Self { entries: v })
    }

    /// Inserts `[start, end)` with `value`.
    ///
    /// Fails without changing the map if the range is empty, inverted or
    /// overlaps an existing entry.
    pub fn insert(&mut self, start: u64, end: u64, value: T) -> Result<(), RangeError> {
        validate(start, end)?;
        let idx = self.entries.partition_point(|e| e.0 < start);
        if let Some(prev) = idx.checked_sub(1).and_then(|i| self.entries.get(i))
            && prev.1 > start
        {
            return Err(RangeError::Overlap {
                existing_start: prev.0,
                existing_end: prev.1,
                start,
                end,
            });
        }
        if let Some(next) = self.entries.get(idx)
            && next.0 < end
        {
            return Err(RangeError::Overlap {
                existing_start: next.0,
                existing_end: next.1,
                start,
                end,
            });
        }
        self.entries.insert(idx, (start, end, value));
        Ok(())
    }

    /// Returns the range containing `addr` and its value.
    pub fn lookup(&self, addr: u64) -> Option<(u64, u64, &T)> {
        let idx = self.entries.partition_point(|e| e.0 <= addr);
        let (start, end, value) = self.entries.get(idx.checked_sub(1)?)?;
        (addr < *end).then_some((*start, *end, value))
    }

    /// Returns the value of the range containing `addr` and the offset of
    /// `addr` from that range's start.
    pub fn lookup_with_offset(&self, addr: u64) -> Option<(&T, u64)> {
        self.lookup(addr)
            .map(|(start, _, value)| (value, addr - start))
    }

    /// Returns every range intersecting `[lo, hi)`, in ascending order.
    ///
    /// An empty or inverted query (`lo >= hi`) returns nothing.
    pub fn range_query(&self, lo: u64, hi: u64) -> Vec<(u64, u64, &T)> {
        self.intersecting(lo, hi)
            .iter()
            .map(|(s, e, v)| (*s, *e, v))
            .collect()
    }

    /// Returns the uncovered sub-ranges of `[lo, hi)`, in ascending order.
    ///
    /// An empty or inverted query (`lo >= hi`) returns nothing.
    pub fn gaps(&self, lo: u64, hi: u64) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        if lo >= hi {
            return out;
        }
        let mut cursor = lo;
        for &(start, end, _) in self.intersecting(lo, hi) {
            if start > cursor {
                out.push((cursor, start));
            }
            cursor = cursor.max(end);
        }
        if cursor < hi {
            out.push((cursor, hi));
        }
        out
    }

    /// Number of ranges in the map.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the map has no ranges.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterates over all ranges in ascending order.
    pub fn iter(&self) -> impl Iterator<Item = (u64, u64, &T)> + '_ {
        self.entries.iter().map(|(s, e, v)| (*s, *e, v))
    }

    /// Slice of entries intersecting `[lo, hi)`.
    fn intersecting(&self, lo: u64, hi: u64) -> &[(u64, u64, T)] {
        if lo >= hi {
            return &[];
        }
        // Disjoint non-empty ranges sorted by start are also sorted by end.
        let first = self.entries.partition_point(|e| e.1 <= lo);
        let last = self.entries.partition_point(|e| e.0 < hi);
        self.entries.get(first..last.max(first)).unwrap_or(&[])
    }
}

//! Reference-designator parsing, natural sorting, compact range formatting, and BOM grouping.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

/// A parsed PCB reference designator such as `R12` or `U3A`.
///
/// Parsed prefixes and suffixes are normalized to ASCII uppercase, and
/// leading zeros in the numeric component are stripped in canonical [`Display`]
/// output (so `r01` and `R1` parse to equal `RefDes` values).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RefDes {
    pub prefix: String,
    pub number: u32,
    pub suffix: String,
}

impl RefDes {
    /// Parses a reference designator of the form `[A-Z]+[0-9]+[A-Z]*` (ASCII,
    /// case-insensitive, leading/trailing whitespace trimmed).
    ///
    /// Leading zeros in the numeric portion are allowed and canonicalized away.
    /// Returns a [`RefDesError`] for empty inputs, missing prefix/number, invalid
    /// characters, or numbers overflowing `u32`.
    pub fn parse(s: &str) -> Result<Self, RefDesError> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(RefDesError::Empty);
        }

        if !trimmed.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(RefDesError::BadChar(trimmed.to_string()));
        }

        let bytes = trimmed.as_bytes();
        let mut idx = 0usize;

        while idx < bytes.len() && bytes[idx].is_ascii_alphabetic() {
            idx += 1;
        }
        if idx == 0 {
            return Err(RefDesError::NoPrefix(trimmed.to_string()));
        }
        let prefix = trimmed[..idx].to_ascii_uppercase();

        let num_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == num_start {
            return Err(RefDesError::NoNumber(trimmed.to_string()));
        }
        let number = trimmed[num_start..idx]
            .parse::<u32>()
            .map_err(|_| RefDesError::NumberOverflow(trimmed.to_string()))?;

        let suffix_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_alphabetic() {
            idx += 1;
        }
        if idx != bytes.len() {
            return Err(RefDesError::BadChar(trimmed.to_string()));
        }
        let suffix = trimmed[suffix_start..idx].to_ascii_uppercase();

        Ok(Self {
            prefix,
            number,
            suffix,
        })
    }
}

impl fmt::Display for RefDes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}{}", self.prefix, self.number, self.suffix)
    }
}

impl FromStr for RefDes {
    type Err = RefDesError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// A grouped Bill of Materials line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BomLine {
    pub value: String,
    pub footprint: String,
    pub refs: Vec<RefDes>,
    pub quantity: usize,
    pub ref_string: String,
}

/// Errors produced while parsing reference designators or grouping a BOM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefDesError {
    /// The input was empty or contained only whitespace.
    Empty,
    /// No leading ASCII alphabetic prefix was present.
    NoPrefix(String),
    /// No decimal numeric portion followed the prefix.
    NoNumber(String),
    /// An invalid character or unexpected trailing digit was encountered.
    BadChar(String),
    /// The numeric portion exceeded `u32::MAX`.
    NumberOverflow(String),
    /// A canonical reference designator appeared more than once.
    Duplicate(String),
}

impl fmt::Display for RefDesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "reference designator is empty"),
            Self::NoPrefix(s) => write!(f, "reference designator missing prefix: {s}"),
            Self::NoNumber(s) => write!(f, "reference designator missing number: {s}"),
            Self::BadChar(s) => write!(f, "reference designator contains invalid character: {s}"),
            Self::NumberOverflow(s) => write!(f, "reference designator number overflows u32: {s}"),
            Self::Duplicate(s) => write!(f, "duplicate reference designator: {s}"),
        }
    }
}

impl std::error::Error for RefDesError {}

/// Compares two reference designators in natural order: `prefix`, then `number`,
/// then `suffix`.
pub fn natural_cmp(a: &RefDes, b: &RefDes) -> Ordering {
    a.prefix
        .cmp(&b.prefix)
        .then_with(|| a.number.cmp(&b.number))
        .then_with(|| a.suffix.cmp(&b.suffix))
}

/// Formats a slice of reference designators into a compact comma-separated string.
///
/// The input is sorted in natural order before formatting. Runs of 3 or more
/// consecutive numbers sharing the same prefix and an empty suffix collapse to
/// `R1-R4`; pairs are listed individually (e.g. `R9, R10`). Designators with a
/// non-empty suffix are never collapsed into a range.
pub fn compact_ranges(refs: &[RefDes]) -> String {
    if refs.is_empty() {
        return String::new();
    }

    let mut sorted = refs.to_vec();
    sorted.sort_by(natural_cmp);

    let mut tokens = Vec::with_capacity(sorted.len());
    let mut i = 0usize;

    while i < sorted.len() {
        let start = &sorted[i];
        if start.suffix.is_empty() {
            let mut j = i + 1;
            while j < sorted.len()
                && sorted[j].prefix == start.prefix
                && sorted[j].suffix.is_empty()
                && sorted[j - 1].number.checked_add(1) == Some(sorted[j].number)
            {
                j += 1;
            }
            let run_len = j - i;
            if run_len >= 3 {
                let end = &sorted[j - 1];
                tokens.push(format!("{start}-{end}"));
            } else {
                for item in &sorted[i..j] {
                    tokens.push(item.to_string());
                }
            }
            i = j;
        } else {
            tokens.push(start.to_string());
            i += 1;
        }
    }

    tokens.join(", ")
}

/// Groups `(refdes, value, footprint)` tuples into deterministic BOM lines.
///
/// The grouping key is `(value.trim(), footprint.trim())` compared
/// case-sensitively. Duplicate reference designators across the entire input
/// (including canonical equivalents such as `R01` and `R1`, or `r2a` and `R2A`)
/// return [`RefDesError::Duplicate`]. References inside each line are sorted
/// naturally, and lines are ordered by the natural order of their first
/// reference designator.
pub fn group_bom(parts: &[(String, String, String)]) -> Result<Vec<BomLine>, RefDesError> {
    let mut seen: BTreeSet<RefDes> = BTreeSet::new();
    let mut groups: BTreeMap<(String, String), Vec<RefDes>> = BTreeMap::new();

    for (refdes_raw, value_raw, footprint_raw) in parts {
        let refdes = RefDes::parse(refdes_raw)?;
        if !seen.insert(refdes.clone()) {
            return Err(RefDesError::Duplicate(refdes.to_string()));
        }

        let key = (
            value_raw.trim().to_string(),
            footprint_raw.trim().to_string(),
        );
        groups.entry(key).or_default().push(refdes);
    }

    let mut lines: Vec<BomLine> = groups
        .into_iter()
        .map(|((value, footprint), mut refs)| {
            refs.sort_by(natural_cmp);
            let quantity = refs.len();
            let ref_string = compact_ranges(&refs);
            BomLine {
                value,
                footprint,
                refs,
                quantity,
                ref_string,
            }
        })
        .collect();

    lines.sort_by(|a, b| match (a.refs.first(), b.refs.first()) {
        (Some(ra), Some(rb)) => natural_cmp(ra, rb),
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    });

    Ok(lines)
}

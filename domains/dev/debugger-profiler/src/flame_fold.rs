//! Folded-stack ("collapsed") profile format used by flame graph tools.
//!
//! Each line holds one call stack, root first, frames separated by `;`, then
//! whitespace and a sample count: `main;solve;cg_iter 42`. The count is the
//! last whitespace-separated token, so frame names may contain spaces.
//!
//! Parsing fails closed: a missing, non-numeric, signed or `u64`-overflowing
//! count, an empty frame (`a;;b`) and an aggregate that overflows `u64` are
//! errors. Zero counts are accepted but leave no entry. All arithmetic is
//! checked, and the profile keeps the invariant that its [`total`] fits in a
//! `u64`, so every derived count (self, inclusive) fits too.
//!
//! [`total`]: FoldedProfile::total

use std::collections::BTreeMap;
use std::fmt;

/// Errors from parsing or building a folded profile.
///
/// Every variant carries the 1-based line number of the offending input
/// line. Errors from [`FoldedProfile::add`] and [`FoldedProfile::merge`],
/// which have no input text, carry line `0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FoldError {
    /// The line (or the frame list given to `add`) has no frames.
    EmptyLine(usize),
    /// The line has no whitespace-separated count token.
    MissingCount(usize),
    /// The count token is not a plain unsigned decimal integer.
    BadCount(usize),
    /// A frame is empty or whitespace-only, for example the middle of `a;;b`.
    EmptyFrame(usize),
    /// A count, or the sum of counts, does not fit in a `u64`.
    Overflow(usize),
    /// A frame passed to `add` contains `;`, a line break, or leading or
    /// trailing whitespace, so it could not round-trip through the text form.
    InvalidFrame(usize),
}

impl fmt::Display for FoldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyLine(line) => write!(f, "line {line}: stack has no frames"),
            Self::MissingCount(line) => write!(f, "line {line}: missing sample count"),
            Self::BadCount(line) => write!(f, "line {line}: count is not an unsigned integer"),
            Self::EmptyFrame(line) => write!(f, "line {line}: empty frame name"),
            Self::Overflow(line) => write!(f, "line {line}: sample count overflows u64"),
            Self::InvalidFrame(line) => write!(f, "line {line}: frame cannot be folded"),
        }
    }
}

impl std::error::Error for FoldError {}

/// Sample counts per unique call stack (root frame first).
///
/// Entries always have a non-zero count and valid frames, and the sum of all
/// counts fits in a `u64`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FoldedProfile {
    stacks: BTreeMap<Vec<String>, u64>,
    total: u64,
}

/// Parses folded-stack text.
///
/// Lines may end in `\n` or `\r\n`; blank lines are skipped. Frames are
/// trimmed of surrounding whitespace, and repeated stacks are summed.
pub fn parse_folded(text: &str) -> Result<FoldedProfile, FoldError> {
    let mut profile = FoldedProfile::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line_no = index + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw).trim();
        if line.is_empty() {
            continue;
        }
        let (stack, count) = split_count(line, line_no)?;
        let frames = stack
            .split(';')
            .map(|frame| {
                let frame = frame.trim();
                if frame.is_empty() {
                    Err(FoldError::EmptyFrame(line_no))
                } else {
                    Ok(frame)
                }
            })
            .collect::<Result<Vec<&str>, FoldError>>()?;
        profile.insert(&frames, count, line_no)?;
    }
    Ok(profile)
}

/// Splits a trimmed, non-empty line into its stack text and parsed count.
fn split_count(line: &str, line_no: usize) -> Result<(&str, u64), FoldError> {
    let Some((ws_start, _)) = line.char_indices().rfind(|(_, c)| c.is_whitespace()) else {
        return Err(FoldError::MissingCount(line_no));
    };
    let count_text = line[ws_start..].trim_start();
    let stack = line[..ws_start].trim_end();
    if stack.is_empty() {
        return Err(FoldError::EmptyLine(line_no));
    }
    Ok((stack, parse_count(count_text, line_no)?))
}

/// Parses an unsigned decimal count; signs, separators and other characters
/// are rejected, as are values above `u64::MAX`.
fn parse_count(text: &str, line_no: usize) -> Result<u64, FoldError> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(FoldError::BadCount(line_no));
    }
    text.bytes().try_fold(0u64, |acc, digit| {
        acc.checked_mul(10)
            .and_then(|acc| acc.checked_add(u64::from(digit - b'0')))
            .ok_or(FoldError::Overflow(line_no))
    })
}

/// Checks that a frame can be written and parsed back unchanged.
fn validate_frame(frame: &str, line_no: usize) -> Result<(), FoldError> {
    if frame.trim().is_empty() {
        return Err(FoldError::EmptyFrame(line_no));
    }
    if frame.contains([';', '\n', '\r']) || frame.trim() != frame {
        return Err(FoldError::InvalidFrame(line_no));
    }
    Ok(())
}

impl FoldedProfile {
    /// Creates an empty profile.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the stacks and their (non-zero) counts.
    pub fn stacks(&self) -> &BTreeMap<Vec<String>, u64> {
        &self.stacks
    }

    /// Returns `true` when the profile holds no samples.
    pub fn is_empty(&self) -> bool {
        self.stacks.is_empty()
    }

    /// Adds `count` samples to the stack `frames` (root first).
    ///
    /// A zero count is validated but stores nothing. On error the profile is
    /// left unchanged.
    pub fn add(&mut self, frames: &[&str], count: u64) -> Result<(), FoldError> {
        self.insert(frames, count, 0)
    }

    fn insert(&mut self, frames: &[&str], count: u64, line_no: usize) -> Result<(), FoldError> {
        if frames.is_empty() {
            return Err(FoldError::EmptyLine(line_no));
        }
        for frame in frames {
            validate_frame(frame, line_no)?;
        }
        if count == 0 {
            return Ok(());
        }
        let new_total = self
            .total
            .checked_add(count)
            .ok_or(FoldError::Overflow(line_no))?;
        let key: Vec<String> = frames.iter().map(|frame| (*frame).to_owned()).collect();
        let slot = self.stacks.entry(key).or_insert(0);
        // The stack count never exceeds the total, which just passed the
        // checked addition, so this cannot overflow.
        *slot = slot
            .checked_add(count)
            .ok_or(FoldError::Overflow(line_no))?;
        self.total = new_total;
        Ok(())
    }

    /// Writes the profile as folded text: one `frames count` line per stack,
    /// each ending in `\n`, sorted byte-lexicographically by line.
    pub fn to_folded(&self) -> String {
        let mut lines: Vec<String> = self
            .stacks
            .iter()
            .map(|(frames, count)| format!("{} {count}\n", frames.join(";")))
            .collect();
        lines.sort_unstable();
        lines.concat()
    }

    /// Total number of samples.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Samples where each frame is the leaf (top of stack).
    pub fn self_counts(&self) -> BTreeMap<String, u64> {
        let mut counts = BTreeMap::new();
        for (frames, &count) in &self.stacks {
            if let Some(leaf) = frames.last() {
                let slot = counts.entry(leaf.clone()).or_insert(0u64);
                // Bounded by `total`, which fits in a u64.
                *slot = slot.saturating_add(count);
            }
        }
        counts
    }

    /// Samples where each frame appears anywhere on the stack. A frame that
    /// recurses is counted once per stack.
    pub fn inclusive_counts(&self) -> BTreeMap<String, u64> {
        let mut counts = BTreeMap::new();
        for (frames, &count) in &self.stacks {
            let mut seen: Vec<&String> = frames.iter().collect();
            seen.sort_unstable();
            seen.dedup();
            for frame in seen {
                let slot = counts.entry(frame.clone()).or_insert(0u64);
                // Bounded by `total`, which fits in a u64.
                *slot = slot.saturating_add(count);
            }
        }
        counts
    }

    /// Returns the stacks that start with `prefix`, unchanged. An empty
    /// prefix keeps every stack.
    pub fn filter_prefix(&self, prefix: &[&str]) -> FoldedProfile {
        let mut filtered = FoldedProfile::new();
        for (frames, &count) in &self.stacks {
            let matches = frames.len() >= prefix.len()
                && frames.iter().zip(prefix).all(|(frame, want)| frame == want);
            if matches {
                filtered.stacks.insert(frames.clone(), count);
                // A subset of a profile whose total fits in a u64.
                filtered.total = filtered.total.saturating_add(count);
            }
        }
        filtered
    }

    /// Adds every stack of `other` into `self`. On overflow `self` is left
    /// unchanged.
    pub fn merge(&mut self, other: &FoldedProfile) -> Result<(), FoldError> {
        let new_total = self
            .total
            .checked_add(other.total)
            .ok_or(FoldError::Overflow(0))?;
        for (frames, &count) in &other.stacks {
            let slot = self.stacks.entry(frames.clone()).or_insert(0);
            // Each stack count is bounded by `new_total`, checked above.
            *slot = slot.checked_add(count).ok_or(FoldError::Overflow(0))?;
        }
        self.total = new_total;
        Ok(())
    }
}

//! Liang/Knuth pattern-based word hyphenation.
//!
//! Callers supply TeX-style hyphenation patterns (e.g. `hy3ph`, `.ab1`, `3tion.`)
//! and optional hyphenation exceptions (e.g. `hy-phen-ation`). No language data
//! is bundled.
//!
//! # Algorithm
//!
//! Each word is wrapped with boundary markers (`.word.`), lowercased via
//! char-wise Unicode lowercasing, and matched against every substring stored in
//! a deterministic `BTreeMap`-backed arena trie. Overlapping pattern digit
//! vectors are combined by element-wise maximum; odd resulting values mark
//! break opportunities unless overridden by the exceptions table.

use std::collections::BTreeMap;
use std::fmt;

/// Default minimum characters required before the first hyphenation break.
pub const DEFAULT_LEFT_MIN: usize = 2;

/// Default minimum characters required after the last hyphenation break.
pub const DEFAULT_RIGHT_MIN: usize = 3;

/// Configuration controlling allowed hyphenation break margins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HyphenOptions {
    /// Minimum number of Unicode scalar values before the first break.
    pub left_min: usize,
    /// Minimum number of Unicode scalar values after the last break.
    pub right_min: usize,
}

impl HyphenOptions {
    /// Creates options with the specified left and right minimum margins.
    pub const fn new(left_min: usize, right_min: usize) -> Self {
        Self {
            left_min,
            right_min,
        }
    }
}

impl Default for HyphenOptions {
    fn default() -> Self {
        Self {
            left_min: DEFAULT_LEFT_MIN,
            right_min: DEFAULT_RIGHT_MIN,
        }
    }
}

/// Validation errors returned when parsing hyphenation patterns or exceptions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HyphenError {
    /// A pattern token was empty.
    EmptyPattern,
    /// A pattern token violated TeX pattern syntax.
    MalformedPattern { pattern: String, reason: String },
    /// An exception token violated exception syntax.
    MalformedException { exception: String, reason: String },
    /// Two exceptions defined different break points for the same lowercased word.
    ConflictingException { word: String },
}

impl fmt::Display for HyphenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HyphenError::EmptyPattern => write!(f, "empty hyphenation pattern"),
            HyphenError::MalformedPattern { pattern, reason } => {
                write!(f, "malformed hyphenation pattern '{pattern}': {reason}")
            }
            HyphenError::MalformedException { exception, reason } => {
                write!(f, "malformed hyphenation exception '{exception}': {reason}")
            }
            HyphenError::ConflictingException { word } => {
                write!(f, "conflicting hyphenation exceptions for word '{word}'")
            }
        }
    }
}

impl std::error::Error for HyphenError {}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct TrieNode {
    children: BTreeMap<char, usize>,
    levels: Option<Vec<u8>>,
}

/// Compiled Liang/Knuth hyphenation pattern trie and exception table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HyphenPatterns {
    trie: Vec<TrieNode>,
    exceptions: BTreeMap<String, Vec<usize>>,
    pattern_count: usize,
}

impl Default for HyphenPatterns {
    fn default() -> Self {
        Self::new()
    }
}

impl HyphenPatterns {
    /// Creates an empty pattern set with no patterns or exceptions.
    pub fn new() -> Self {
        Self {
            trie: vec![TrieNode::default()],
            exceptions: BTreeMap::new(),
            pattern_count: 0,
        }
    }

    /// Parses whitespace-separated TeX-style patterns and exceptions.
    ///
    /// Empty or whitespace-only inputs produce an empty rule set without error.
    /// Individual malformed tokens fail closed with [`HyphenError`].
    pub fn parse(patterns_text: &str, exceptions_text: &str) -> Result<Self, HyphenError> {
        let mut table = Self::new();
        for pattern in patterns_text.split_whitespace() {
            table.add_pattern(pattern)?;
        }
        for exception in exceptions_text.split_whitespace() {
            table.add_exception(exception)?;
        }
        Ok(table)
    }

    /// Validates and inserts a single TeX-style pattern (for example `hy3ph` or `.ab1`).
    ///
    /// If another pattern with the same lowercased letter skeleton is already
    /// present, their digit vectors are combined by element-wise maximum so the
    /// result is independent of insertion order.
    pub fn add_pattern(&mut self, pattern: &str) -> Result<(), HyphenError> {
        let (letters, levels) = parse_pattern(pattern)?;
        let mut node_idx = 0usize;
        for ch in letters {
            node_idx = if let Some(&next) = self.trie[node_idx].children.get(&ch) {
                next
            } else {
                let next = self.trie.len();
                self.trie.push(TrieNode::default());
                self.trie[node_idx].children.insert(ch, next);
                next
            };
        }

        match &mut self.trie[node_idx].levels {
            Some(existing) => {
                for (dst, src) in existing.iter_mut().zip(levels.iter()) {
                    if *src > *dst {
                        *dst = *src;
                    }
                }
            }
            None => {
                self.trie[node_idx].levels = Some(levels);
                self.pattern_count += 1;
            }
        }
        Ok(())
    }

    /// Validates and inserts a single TeX-style exception (for example `hy-phen-ation`).
    ///
    /// An exception with no `'-'` suppresses all breaks for that word. Repeating
    /// an identical exception is allowed; conflicting break sets for the same
    /// lowercased word return [`HyphenError::ConflictingException`].
    pub fn add_exception(&mut self, exception: &str) -> Result<(), HyphenError> {
        let (word, breaks) = parse_exception(exception)?;
        match self.exceptions.get(&word) {
            Some(existing) if existing != &breaks => {
                return Err(HyphenError::ConflictingException { word });
            }
            Some(_) => {}
            None => {
                self.exceptions.insert(word, breaks);
            }
        }
        Ok(())
    }

    /// Returns the number of distinct pattern skeletons stored in the trie.
    pub fn pattern_count(&self) -> usize {
        self.pattern_count
    }

    /// Returns the number of exception words stored in the table.
    pub fn exception_count(&self) -> usize {
        self.exceptions.len()
    }

    /// Returns strictly increasing break positions as Unicode scalar (`char`) indices
    /// within `[opts.left_min, char_len - opts.right_min]` (and strictly interior to the word).
    ///
    /// Words shorter than `opts.left_min + opts.right_min` or containing any
    /// non-alphabetic character return an empty `Vec`.
    pub fn hyphenate(&self, word: &str, opts: HyphenOptions) -> Vec<usize> {
        let Some(prepared) = prepare_word(word, opts) else {
            return Vec::new();
        };

        let min_idx = opts.left_min.max(1);
        let max_idx = (prepared.char_len - opts.right_min).min(prepared.char_len - 1);
        if min_idx > max_idx {
            return Vec::new();
        }

        if let Some(exc_breaks) = self.exceptions.get(&prepared.lowercased) {
            return exc_breaks
                .iter()
                .filter_map(|&lc_idx| {
                    prepared
                        .orig_boundaries
                        .get(lc_idx.saturating_add(1))
                        .copied()
                        .flatten()
                })
                .filter(|&orig_idx| orig_idx >= min_idx && orig_idx <= max_idx)
                .collect();
        }

        let max_levels = self.compute_levels(&prepared.wrapped);
        let mut breaks = Vec::new();
        for (slot, &level) in max_levels.iter().enumerate() {
            if level % 2 == 1
                && let Some(orig_idx) = prepared.orig_boundaries[slot]
                && orig_idx >= min_idx
                && orig_idx <= max_idx
            {
                breaks.push(orig_idx);
            }
        }
        breaks
    }

    /// Returns strictly increasing break positions as UTF-8 byte offsets into `word`.
    ///
    /// Every returned byte offset is guaranteed to lie on a UTF-8 char boundary
    /// and corresponds one-to-one with [`Self::hyphenate`].
    pub fn hyphenate_bytes(&self, word: &str, opts: HyphenOptions) -> Vec<usize> {
        let char_breaks = self.hyphenate(word, opts);
        if char_breaks.is_empty() {
            return Vec::new();
        }

        let char_byte_offsets: Vec<usize> = word.char_indices().map(|(b, _)| b).collect();
        char_breaks
            .into_iter()
            .filter_map(|ci| char_byte_offsets.get(ci).copied())
            .collect()
    }

    /// Inserts `separator` (for example `'\u{00AD}'` soft hyphen) at every break
    /// position computed with [`HyphenOptions::default`].
    pub fn hyphenate_with(&self, word: &str, separator: char) -> String {
        self.hyphenate_with_options(word, separator, HyphenOptions::default())
    }

    /// Inserts `separator` at every break position computed with `opts`.
    pub fn hyphenate_with_options(
        &self,
        word: &str,
        separator: char,
        opts: HyphenOptions,
    ) -> String {
        let byte_breaks = self.hyphenate_bytes(word, opts);
        if byte_breaks.is_empty() {
            return word.to_owned();
        }

        let mut out = String::with_capacity(word.len() + byte_breaks.len() * separator.len_utf8());
        let mut cursor = 0usize;
        for byte_pos in byte_breaks {
            out.push_str(&word[cursor..byte_pos]);
            out.push(separator);
            cursor = byte_pos;
        }
        out.push_str(&word[cursor..]);
        out
    }

    fn compute_levels(&self, wrapped: &[char]) -> Vec<u8> {
        let n = wrapped.len();
        let mut max_levels = vec![0u8; n + 1];

        for start in 0..n {
            let mut node_idx = 0usize;
            for (offset, &ch) in wrapped[start..].iter().enumerate() {
                let Some(&next_idx) = self.trie[node_idx].children.get(&ch) else {
                    break;
                };
                node_idx = next_idx;
                if let Some(pat_levels) = &self.trie[node_idx].levels {
                    debug_assert_eq!(pat_levels.len(), offset + 2);
                    for (k, &lvl) in pat_levels.iter().enumerate() {
                        let slot = &mut max_levels[start + k];
                        if lvl > *slot {
                            *slot = lvl;
                        }
                    }
                }
            }
        }

        max_levels
    }
}

struct PreparedWord {
    char_len: usize,
    lowercased: String,
    wrapped: Vec<char>,
    /// Maps a position index in `wrapped` (length `wrapped.len() + 1`) to an
    /// original `char` boundary in the input word, or `None` for the outer
    /// boundary-dot slots or positions inside a multi-char lowercase expansion.
    orig_boundaries: Vec<Option<usize>>,
}

fn prepare_word(word: &str, opts: HyphenOptions) -> Option<PreparedWord> {
    if word.is_empty() {
        return None;
    }

    let mut char_len = 0usize;
    for ch in word.chars() {
        if !ch.is_alphabetic() {
            return None;
        }
        char_len += 1;
    }

    let min_total = opts.left_min.saturating_add(opts.right_min);
    if char_len < 2 || char_len < min_total {
        return None;
    }

    let mut lowercased = String::with_capacity(word.len());
    let mut wrapped = Vec::with_capacity(char_len + 2);
    let mut orig_boundaries = Vec::with_capacity(char_len + 3);

    wrapped.push('.');
    orig_boundaries.push(None);
    orig_boundaries.push(Some(0));

    for (orig_idx, ch) in word.chars().enumerate() {
        let mut iter = ch.to_lowercase().peekable();
        while let Some(lc) = iter.next() {
            lowercased.push(lc);
            wrapped.push(lc);
            if iter.peek().is_some() {
                orig_boundaries.push(None);
            } else {
                orig_boundaries.push(Some(orig_idx + 1));
            }
        }
    }

    wrapped.push('.');
    orig_boundaries.push(None);

    debug_assert_eq!(orig_boundaries.len(), wrapped.len() + 1);

    Some(PreparedWord {
        char_len,
        lowercased,
        wrapped,
        orig_boundaries,
    })
}

fn parse_pattern(raw: &str) -> Result<(Vec<char>, Vec<u8>), HyphenError> {
    if raw.is_empty() {
        return Err(HyphenError::EmptyPattern);
    }

    let mut letters = Vec::with_capacity(raw.len());
    let mut levels = Vec::with_capacity(raw.len() + 1);
    let mut prev_was_digit = false;
    let mut digit_before_leading_dot = false;

    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            if prev_was_digit {
                return Err(HyphenError::MalformedPattern {
                    pattern: raw.to_owned(),
                    reason: "digit run longer than 1 character".to_owned(),
                });
            }
            if letters.is_empty() {
                // Tentatively note a leading digit; rejected if the next char is '.'.
                digit_before_leading_dot = true;
            }
            levels.push(ch as u8 - b'0');
            prev_was_digit = true;
        } else {
            if !prev_was_digit {
                levels.push(0);
            }
            prev_was_digit = false;

            if ch == '.' {
                if letters.is_empty() && digit_before_leading_dot {
                    return Err(HyphenError::MalformedPattern {
                        pattern: raw.to_owned(),
                        reason: "digit before leading boundary '.'".to_owned(),
                    });
                }
                letters.push('.');
            } else if ch.is_alphabetic() {
                digit_before_leading_dot = false;
                let mut iter = ch.to_lowercase();
                if let Some(first) = iter.next() {
                    letters.push(first);
                    for extra in iter {
                        levels.push(0);
                        letters.push(extra);
                    }
                }
            } else {
                return Err(HyphenError::MalformedPattern {
                    pattern: raw.to_owned(),
                    reason: format!("invalid character '{ch}'"),
                });
            }
        }
    }

    if prev_was_digit && letters.last() == Some(&'.') {
        return Err(HyphenError::MalformedPattern {
            pattern: raw.to_owned(),
            reason: "digit after trailing boundary '.'".to_owned(),
        });
    }

    if !prev_was_digit {
        levels.push(0);
    }

    if !letters.iter().any(|&c| c != '.') {
        return Err(HyphenError::MalformedPattern {
            pattern: raw.to_owned(),
            reason: "pattern contains no letters".to_owned(),
        });
    }

    for (idx, &c) in letters.iter().enumerate() {
        if c == '.' && idx != 0 && idx + 1 != letters.len() {
            return Err(HyphenError::MalformedPattern {
                pattern: raw.to_owned(),
                reason: "'.' is only allowed at pattern edges".to_owned(),
            });
        }
    }

    debug_assert_eq!(levels.len(), letters.len() + 1);
    Ok((letters, levels))
}

fn parse_exception(raw: &str) -> Result<(String, Vec<usize>), HyphenError> {
    if raw.is_empty() {
        return Err(HyphenError::MalformedException {
            exception: raw.to_owned(),
            reason: "exception is empty".to_owned(),
        });
    }

    let mut word = String::with_capacity(raw.len());
    let mut breaks = Vec::new();
    let mut lc_char_len = 0usize;
    let mut prev_was_hyphen = true; // Rejects leading '-'.

    for ch in raw.chars() {
        if ch == '-' {
            if prev_was_hyphen {
                return Err(HyphenError::MalformedException {
                    exception: raw.to_owned(),
                    reason: "leading or consecutive '-'".to_owned(),
                });
            }
            breaks.push(lc_char_len);
            prev_was_hyphen = true;
        } else if ch.is_alphabetic() {
            for lc in ch.to_lowercase() {
                word.push(lc);
                lc_char_len += 1;
            }
            prev_was_hyphen = false;
        } else {
            return Err(HyphenError::MalformedException {
                exception: raw.to_owned(),
                reason: format!("invalid character '{ch}'"),
            });
        }
    }

    if prev_was_hyphen {
        return Err(HyphenError::MalformedException {
            exception: raw.to_owned(),
            reason: "trailing '-'".to_owned(),
        });
    }

    Ok((word, breaks))
}

//! Capability-name glob pattern matcher (`core/agent-api`).
//!
//! Provides a pure-`std`, deterministic, Unicode-scalar-value glob compiler and
//! matcher designed for capability names, hierarchical paths, and policy rules.
//!
//! # Pattern Syntax
//!
//! - `?`: matches any single Unicode scalar value except the configured
//!   separator.
//! - `*`: matches zero or more characters except the configured separator.
//! - `**`: matches zero or more characters including the configured separator.
//!   When a separator is configured (e.g. `'/'`), `a/**/b` matches both `a/b`
//!   (zero intermediate segments) and `a/x/y/b`, and `**/b` matches both `b`
//!   and `a/b`. When `separator` is `None`, `*` and `**` are equivalent.
//! - `[abc]`, `[a-z]`, `[!a-z]`: character classes matching a single
//!   non-separator character (or any character when `separator` is `None`). A
//!   leading `]` immediately after `[` or `[!` is treated as a literal `]`
//!   when a subsequent closing `]` exists (e.g. `[]]`, `[]a]`, `[!]]`).
//! - `\x`: escapes the next character `x` so it matches literally.
//!
//! # Complexity & Safety
//!
//! Patterns longer than [`MAX_PATTERN_LEN`] Unicode scalar values are rejected
//! with [`GlobError::TooLong`]. Matching is strictly iterative with
//! `O(len(pattern) * len(text))` worst-case time complexity (no recursion and
//! no exponential backtracking) and never panics on arbitrary UTF-8 inputs.

use std::fmt;

/// Maximum accepted pattern length, in Unicode scalar values (`char`s).
pub const MAX_PATTERN_LEN: usize = 1024;

/// Configuration options controlling glob compilation and matching behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchOptions {
    /// Optional path/hierarchy separator character (default `Some('/')`).
    ///
    /// When `Some(sep)`, `?`, `*`, and character classes do not match `sep`,
    /// while `**` matches across `sep`. When `None`, `*` and `**` are
    /// equivalent and no character is treated specially as a separator.
    pub separator: Option<char>,
    /// When `true`, character comparisons use [`char::to_lowercase`] on both
    /// sides. Defaults to `false` (case-sensitive).
    pub case_insensitive: bool,
}

impl Default for MatchOptions {
    fn default() -> Self {
        Self {
            separator: Some('/'),
            case_insensitive: false,
        }
    }
}

/// Errors returned by [`GlobPattern::compile`] and [`glob_match`].
///
/// Position fields (`pos`) report 0-based Unicode scalar value (`char`) indices
/// within the input pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobError {
    /// The pattern string was empty.
    Empty,
    /// The pattern exceeded [`MAX_PATTERN_LEN`] Unicode scalar values.
    TooLong,
    /// A character class starting at `pos` was not closed with `]`.
    UnclosedClass { pos: usize },
    /// A character class starting at `pos` contained no characters or ranges.
    EmptyClass { pos: usize },
    /// A character range starting at `pos` had a start character greater than
    /// its end character (e.g., `[z-a]`).
    InvalidRange { pos: usize },
    /// The pattern ended with an unescaped trailing `\`.
    DanglingEscape,
}

impl fmt::Display for GlobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("glob pattern must not be empty"),
            Self::TooLong => {
                write!(
                    f,
                    "glob pattern exceeds maximum length of {MAX_PATTERN_LEN} chars"
                )
            }
            Self::UnclosedClass { pos } => {
                write!(f, "unclosed character class starting at char index {pos}")
            }
            Self::EmptyClass { pos } => {
                write!(f, "empty character class at char index {pos}")
            }
            Self::InvalidRange { pos } => {
                write!(f, "invalid character class range at char index {pos}")
            }
            Self::DanglingEscape => f.write_str("dangling trailing '\\' escape in glob pattern"),
        }
    }
}

impl std::error::Error for GlobError {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Literal(char),
    AnyChar,
    AnySeq,
    AnyPath,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

/// A compiled glob pattern that can be matched repeatedly against candidate strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobPattern {
    raw: String,
    options: MatchOptions,
    tokens: Vec<Token>,
    has_any_path: bool,
}

impl GlobPattern {
    /// Compiles `pattern` with the given [`MatchOptions`].
    ///
    /// Fails closed on empty patterns, patterns exceeding [`MAX_PATTERN_LEN`]
    /// chars, unclosed or empty character classes, inverted character ranges,
    /// and trailing unescaped backslashes.
    pub fn compile(pattern: &str, opts: MatchOptions) -> Result<Self, GlobError> {
        if pattern.is_empty() {
            return Err(GlobError::Empty);
        }

        let mut chars = Vec::with_capacity(pattern.len().min(MAX_PATTERN_LEN));
        for ch in pattern.chars() {
            if chars.len() == MAX_PATTERN_LEN {
                return Err(GlobError::TooLong);
            }
            chars.push(ch);
        }

        let mut tokens = Vec::new();
        let mut has_any_path = false;
        let mut i = 0;

        while i < chars.len() {
            match chars[i] {
                '?' => {
                    tokens.push(Token::AnyChar);
                    i += 1;
                }
                '*' => {
                    let start = i;
                    while i < chars.len() && chars[i] == '*' {
                        i += 1;
                    }
                    if i - start == 1 {
                        tokens.push(Token::AnySeq);
                    } else {
                        has_any_path = true;
                        tokens.push(Token::AnyPath);
                    }
                }
                '\\' => {
                    if i + 1 >= chars.len() {
                        return Err(GlobError::DanglingEscape);
                    }
                    tokens.push(Token::Literal(chars[i + 1]));
                    i += 2;
                }
                '[' => {
                    let (token, next_i) = parse_class(&chars, i)?;
                    tokens.push(token);
                    i = next_i;
                }
                ch => {
                    tokens.push(Token::Literal(ch));
                    i += 1;
                }
            }
        }

        Ok(Self {
            raw: pattern.to_string(),
            options: opts,
            tokens,
            has_any_path,
        })
    }

    /// Returns the original pattern string slice used to compile this pattern.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Returns the [`MatchOptions`] this pattern was compiled with.
    #[must_use]
    pub const fn options(&self) -> MatchOptions {
        self.options
    }

    /// Returns `true` if `text` matches this compiled glob pattern in full.
    #[must_use]
    pub fn is_match(&self, text: &str) -> bool {
        if !self.has_any_path || self.options.separator.is_none() {
            self.is_match_two_pointer(text)
        } else {
            self.is_match_nfa(text)
        }
    }

    /// Iterative two-pointer backtracking matcher for patterns without `**`
    /// (or when `separator` is `None`, where `*` and `**` are equivalent).
    ///
    /// Runs in `O(len(pattern) * len(text))` worst-case time and `O(1)` space.
    fn is_match_two_pointer(&self, text: &str) -> bool {
        let tokens = &self.tokens;
        let sep = self.options.separator;
        let ci = self.options.case_insensitive;

        let mut pi: usize = 0;
        let mut ti: usize = 0;
        let mut star_pi: Option<usize> = None;
        let mut star_ti: usize = 0;

        while ti < text.len() {
            let Some(ch) = text[ti..].chars().next() else {
                break;
            };
            let ch_len = ch.len_utf8();

            if pi < tokens.len() {
                match &tokens[pi] {
                    Token::AnySeq | Token::AnyPath => {
                        star_pi = Some(pi + 1);
                        star_ti = ti;
                        pi += 1;
                        continue;
                    }
                    Token::AnyChar if !is_sep(ch, sep, ci) => {
                        pi += 1;
                        ti += ch_len;
                        continue;
                    }
                    Token::Literal(lit) if chars_equal(ch, *lit, ci) => {
                        pi += 1;
                        ti += ch_len;
                        continue;
                    }
                    Token::Class { negated, ranges }
                        if !is_sep(ch, sep, ci) && class_matches(ch, *negated, ranges, ci) =>
                    {
                        pi += 1;
                        ti += ch_len;
                        continue;
                    }
                    _ => {}
                }
            }

            if let Some(resume_pi) = star_pi
                && let Some(star_ch) = text[star_ti..].chars().next()
                && !is_sep(star_ch, sep, ci)
            {
                star_ti += star_ch.len_utf8();
                ti = star_ti;
                pi = resume_pi;
                continue;
            }

            return false;
        }

        while pi < tokens.len() && matches!(tokens[pi], Token::AnySeq | Token::AnyPath) {
            pi += 1;
        }

        pi == tokens.len()
    }

    /// Iterative NFA state-set matcher for patterns containing `**` when a
    /// separator is configured.
    ///
    /// Handles arbitrary combinations of `*`, `**`, `/**/`, and `**/` with
    /// exact semantics in `O(len(pattern) * len(text))` worst-case time and
    /// `O(len(pattern))` space.
    fn is_match_nfa(&self, text: &str) -> bool {
        let tokens = &self.tokens;
        let n = tokens.len();
        let sep = self.options.separator;
        let ci = self.options.case_insensitive;

        // Precompute which `AnyPath` tokens may collapse a trailing separator
        // to match zero directory segments (e.g. `a/**/b` -> `a/b`, `**/b` -> `b`,
        // `a/**/` -> `a/`).
        let mut collapsible = vec![false; n];
        if let Some(sep_ch) = sep {
            for s in 0..n {
                if matches!(tokens[s], Token::AnyPath)
                    && s + 1 < n
                    && matches!(tokens[s + 1], Token::Literal(c) if chars_equal(c, sep_ch, ci))
                {
                    let preceded_by_sep = s > 0
                        && matches!(tokens[s - 1], Token::Literal(c) if chars_equal(c, sep_ch, ci));
                    let at_start_with_suffix = s == 0 && s + 2 < n;
                    if preceded_by_sep || at_start_with_suffix {
                        collapsible[s] = true;
                    }
                }
            }
        }

        let state_count = n + 1;
        let mut curr_active = Vec::with_capacity(state_count);
        let mut next_active = Vec::with_capacity(state_count);
        let mut worklist = Vec::with_capacity(state_count);
        let mut in_next = vec![0u64; state_count];
        let mut entered_epoch = vec![0u64; state_count];

        let mut epoch: u64 = 1;

        // Seed initial state 0 with its epsilon closure.
        add_entered(
            0,
            tokens,
            &collapsible,
            epoch,
            &mut worklist,
            &mut entered_epoch,
            &mut in_next,
            &mut curr_active,
        );

        for ch in text.chars() {
            if curr_active.is_empty() {
                return false;
            }
            epoch += 1;
            next_active.clear();

            for &s in &curr_active {
                if s >= n {
                    continue;
                }
                match &tokens[s] {
                    Token::Literal(lit) => {
                        if chars_equal(ch, *lit, ci) {
                            add_entered(
                                s + 1,
                                tokens,
                                &collapsible,
                                epoch,
                                &mut worklist,
                                &mut entered_epoch,
                                &mut in_next,
                                &mut next_active,
                            );
                        }
                    }
                    Token::AnyChar => {
                        if !is_sep(ch, sep, ci) {
                            add_entered(
                                s + 1,
                                tokens,
                                &collapsible,
                                epoch,
                                &mut worklist,
                                &mut entered_epoch,
                                &mut in_next,
                                &mut next_active,
                            );
                        }
                    }
                    Token::Class { negated, ranges } => {
                        if !is_sep(ch, sep, ci) && class_matches(ch, *negated, ranges, ci) {
                            add_entered(
                                s + 1,
                                tokens,
                                &collapsible,
                                epoch,
                                &mut worklist,
                                &mut entered_epoch,
                                &mut in_next,
                                &mut next_active,
                            );
                        }
                    }
                    Token::AnySeq => {
                        if !is_sep(ch, sep, ci) {
                            add_looped(
                                s,
                                tokens,
                                &collapsible,
                                epoch,
                                &mut worklist,
                                &mut entered_epoch,
                                &mut in_next,
                                &mut next_active,
                            );
                        }
                    }
                    Token::AnyPath => {
                        add_looped(
                            s,
                            tokens,
                            &collapsible,
                            epoch,
                            &mut worklist,
                            &mut entered_epoch,
                            &mut in_next,
                            &mut next_active,
                        );
                    }
                }
            }

            std::mem::swap(&mut curr_active, &mut next_active);
        }

        curr_active.contains(&n)
    }
}

/// Convenience helper that compiles `pattern` with [`MatchOptions::default()`]
/// and tests whether `text` matches it.
pub fn glob_match(pattern: &str, text: &str) -> Result<bool, GlobError> {
    let compiled = GlobPattern::compile(pattern, MatchOptions::default())?;
    Ok(compiled.is_match(text))
}

#[allow(clippy::too_many_arguments)]
fn add_entered(
    start: usize,
    tokens: &[Token],
    collapsible: &[bool],
    epoch: u64,
    worklist: &mut Vec<usize>,
    entered_epoch: &mut [u64],
    in_next: &mut [u64],
    active: &mut Vec<usize>,
) {
    worklist.push(start);
    while let Some(s) = worklist.pop() {
        if entered_epoch[s] == epoch {
            continue;
        }
        entered_epoch[s] = epoch;
        if in_next[s] != epoch {
            in_next[s] = epoch;
            active.push(s);
        }
        if s < tokens.len() {
            match tokens[s] {
                Token::AnySeq => worklist.push(s + 1),
                Token::AnyPath => {
                    worklist.push(s + 1);
                    if collapsible[s] {
                        worklist.push(s + 2);
                    }
                }
                Token::Literal(_) | Token::AnyChar | Token::Class { .. } => {}
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn add_looped(
    state: usize,
    tokens: &[Token],
    collapsible: &[bool],
    epoch: u64,
    worklist: &mut Vec<usize>,
    entered_epoch: &mut [u64],
    in_next: &mut [u64],
    active: &mut Vec<usize>,
) {
    if in_next[state] != epoch {
        in_next[state] = epoch;
        active.push(state);
    }
    add_entered(
        state + 1,
        tokens,
        collapsible,
        epoch,
        worklist,
        entered_epoch,
        in_next,
        active,
    );
}

fn has_closing_bracket(chars: &[char], mut idx: usize) -> bool {
    while idx < chars.len() {
        match chars[idx] {
            '\\' => idx += 2,
            ']' => return true,
            _ => idx += 1,
        }
    }
    false
}

fn parse_class(chars: &[char], open_pos: usize) -> Result<(Token, usize), GlobError> {
    let mut i = open_pos + 1;
    if i >= chars.len() {
        return Err(GlobError::UnclosedClass { pos: open_pos });
    }

    let negated = if chars[i] == '!' {
        i += 1;
        true
    } else {
        false
    };

    if i >= chars.len() {
        return Err(GlobError::UnclosedClass { pos: open_pos });
    }

    // If the first character inside `[` or `[!` is `]`:
    // - When another unescaped `]` follows later in the pattern, the first `]`
    //   is treated as a literal member of the class (e.g. `[]]`, `[]a]`, `[!]]`).
    // - Otherwise, the class is empty (`[]` or `[!]`).
    if chars[i] == ']' && !has_closing_bracket(chars, i + 1) {
        return Err(GlobError::EmptyClass { pos: open_pos });
    }

    let mut ranges = Vec::new();
    let mut first_in_class = true;
    let mut closed = false;

    while i < chars.len() {
        if !first_in_class && chars[i] == ']' {
            i += 1;
            closed = true;
            break;
        }
        first_in_class = false;

        let elem_pos = i;
        let start_ch = if chars[i] == '\\' {
            if i + 1 >= chars.len() {
                return Err(GlobError::DanglingEscape);
            }
            let c = chars[i + 1];
            i += 2;
            c
        } else {
            let c = chars[i];
            i += 1;
            c
        };

        if i < chars.len() && chars[i] == '-' && i + 1 < chars.len() && chars[i + 1] != ']' {
            i += 1; // consume '-'
            let end_ch = if chars[i] == '\\' {
                if i + 1 >= chars.len() {
                    return Err(GlobError::DanglingEscape);
                }
                let c = chars[i + 1];
                i += 2;
                c
            } else {
                let c = chars[i];
                i += 1;
                c
            };
            if start_ch > end_ch {
                return Err(GlobError::InvalidRange { pos: elem_pos });
            }
            ranges.push((start_ch, end_ch));
        } else {
            ranges.push((start_ch, start_ch));
        }
    }

    if !closed {
        return Err(GlobError::UnclosedClass { pos: open_pos });
    }
    if ranges.is_empty() {
        return Err(GlobError::EmptyClass { pos: open_pos });
    }

    Ok((Token::Class { negated, ranges }, i))
}

fn is_sep(ch: char, sep: Option<char>, case_insensitive: bool) -> bool {
    match sep {
        Some(s) => chars_equal(ch, s, case_insensitive),
        None => false,
    }
}

fn chars_equal(a: char, b: char, case_insensitive: bool) -> bool {
    if !case_insensitive {
        a == b
    } else {
        a == b || a.to_lowercase().eq(b.to_lowercase())
    }
}

fn char_in_range(ch: char, lo: char, hi: char, case_insensitive: bool) -> bool {
    if ch >= lo && ch <= hi {
        return true;
    }
    if !case_insensitive {
        return false;
    }
    if lo == hi {
        return ch.to_lowercase().eq(lo.to_lowercase());
    }
    if lo.to_lowercase().le(hi.to_lowercase())
        && ch.to_lowercase().ge(lo.to_lowercase())
        && ch.to_lowercase().le(hi.to_lowercase())
    {
        return true;
    }
    let mut lower = ch.to_lowercase();
    if let (Some(cl), None) = (lower.next(), lower.next())
        && cl >= lo
        && cl <= hi
    {
        return true;
    }
    let mut upper = ch.to_uppercase();
    if let (Some(cu), None) = (upper.next(), upper.next())
        && cu >= lo
        && cu <= hi
    {
        return true;
    }
    false
}

fn class_matches(ch: char, negated: bool, ranges: &[(char, char)], case_insensitive: bool) -> bool {
    let matched = ranges
        .iter()
        .any(|&(lo, hi)| char_in_range(ch, lo, hi, case_insensitive));
    if negated { !matched } else { matched }
}

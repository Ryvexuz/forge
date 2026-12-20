//! Identifier word splitting, case conversion and case-insensitive subword
//! matching.
//!
//! Splits identifiers on `_`, `-`, whitespace/punctuation separators,
//! digit/letter transitions, lower-to-upper transitions and acronym boundaries
//! (e.g. `HTTPServer` -> `["http", "server"]`). All functions are pure,
//! deterministic across platforms and never panic.

use std::mem;

const BASE_SCORE: u32 = 1000;
const SKIP_PENALTY: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Upper,
    Lower,
    Digit,
    Sep,
}

#[inline]
fn classify(c: char) -> CharClass {
    if c.is_ascii_uppercase() {
        CharClass::Upper
    } else if c.is_ascii_lowercase() {
        CharClass::Lower
    } else if c.is_ascii_digit() {
        CharClass::Digit
    } else if c.is_alphabetic() {
        // Non-ASCII alphabetic characters are treated as lowercase letters.
        CharClass::Lower
    } else {
        CharClass::Sep
    }
}

fn push_capitalized(out: &mut String, word: &str) {
    let mut chars = word.chars();
    if let Some(first) = chars.next() {
        if first.is_ascii() {
            out.push(first.to_ascii_uppercase());
        } else {
            out.extend(first.to_uppercase());
        }
        out.push_str(chars.as_str());
    }
}

fn compute_score(skipped_words: usize, unmatched_chars: usize) -> u32 {
    let skip_penalty = u32::try_from(skipped_words)
        .unwrap_or(u32::MAX)
        .saturating_mul(SKIP_PENALTY);
    let char_penalty = u32::try_from(unmatched_chars).unwrap_or(u32::MAX);
    BASE_SCORE.saturating_sub(skip_penalty.saturating_add(char_penalty))
}

/// Splits an identifier into lowercase words.
///
/// Boundaries occur on `_`, `-`, other non-alphanumeric separators,
/// digit/letter transitions, lower-to-upper transitions and acronym boundaries
/// (`HTTPServer` -> `["http", "server"]`). Non-ASCII alphabetic characters are
/// treated as lowercase letters and lowercased via [`char::to_lowercase`].
///
/// Never returns empty words; an empty or separator-only input yields an empty
/// `Vec`.
#[must_use]
pub fn split_words(ident: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut prev = CharClass::Sep;
    let mut iter = ident.chars().peekable();

    while let Some(c) = iter.next() {
        let cur = classify(c);
        if cur == CharClass::Sep {
            if !current.is_empty() {
                words.push(mem::take(&mut current));
            }
            prev = CharClass::Sep;
            continue;
        }

        if prev != CharClass::Sep {
            let next = iter.peek().copied().map(classify);
            let is_boundary = (prev == CharClass::Digit) != (cur == CharClass::Digit)
                || (prev == CharClass::Lower && cur == CharClass::Upper)
                || (prev == CharClass::Upper
                    && cur == CharClass::Upper
                    && next == Some(CharClass::Lower));
            if is_boundary && !current.is_empty() {
                words.push(mem::take(&mut current));
            }
        }

        if c.is_ascii() {
            current.push(c.to_ascii_lowercase());
        } else {
            current.extend(c.to_lowercase());
        }
        prev = cur;
    }

    if !current.is_empty() {
        words.push(current);
    }

    words
}

/// Converts an identifier to `snake_case`.
///
/// Returns an empty `String` when `ident` contains no words.
#[must_use]
pub fn to_snake(ident: &str) -> String {
    split_words(ident).join("_")
}

/// Converts an identifier to `lowerCamelCase`.
///
/// Returns an empty `String` when `ident` contains no words.
#[must_use]
pub fn to_camel(ident: &str) -> String {
    let words = split_words(ident);
    let mut out = String::new();
    for (index, word) in words.iter().enumerate() {
        if index == 0 {
            out.push_str(word);
        } else {
            push_capitalized(&mut out, word);
        }
    }
    out
}

/// Converts an identifier to `PascalCase`.
///
/// Returns an empty `String` when `ident` contains no words.
#[must_use]
pub fn to_pascal(ident: &str) -> String {
    let words = split_words(ident);
    let mut out = String::new();
    for word in &words {
        push_capitalized(&mut out, word);
    }
    out
}

/// Returns the lowercase acronym formed from the first character of each word
/// in `ident`.
///
/// Returns an empty `String` when `ident` contains no words.
#[must_use]
pub fn acronym(ident: &str) -> String {
    split_words(ident)
        .into_iter()
        .filter_map(|word| word.chars().next())
        .collect()
}

/// Performs case-insensitive subword prefix or acronym matching of `query`
/// against `ident`.
///
/// Matches if every word in `query` is a prefix of identifier words in order,
/// or if `query` (case-insensitively) equals `acronym(ident)`.
///
/// Score is `1000 - 10 * skipped_words - unmatched_chars`, saturating at `0`.
/// Returns `None` if either `query` or `ident` has no words or there is no
/// match.
#[must_use]
pub fn subword_match(query: &str, ident: &str) -> Option<u32> {
    if query.is_empty() || ident.is_empty() {
        return None;
    }

    let ident_words = split_words(ident);
    if ident_words.is_empty() {
        return None;
    }

    let query_words = split_words(query);
    if query_words.is_empty() {
        return None;
    }

    let ident_chars: usize = ident_words.iter().map(|w| w.chars().count()).sum();
    let mut best: Option<u32> = None;

    if query_words.len() <= ident_words.len() {
        let mut idx = 0usize;
        let mut matched_all = true;
        for q in &query_words {
            let mut found = false;
            while idx < ident_words.len() {
                if ident_words[idx].starts_with(q.as_str()) {
                    idx += 1;
                    found = true;
                    break;
                }
                idx += 1;
            }
            if !found {
                matched_all = false;
                break;
            }
        }
        if matched_all {
            let skipped_words = ident_words.len() - query_words.len();
            let query_chars: usize = query_words.iter().map(|w| w.chars().count()).sum();
            let unmatched_chars = ident_chars.saturating_sub(query_chars);
            best = Some(compute_score(skipped_words, unmatched_chars));
        }
    }

    let ident_acronym: String = ident_words
        .iter()
        .filter_map(|word| word.chars().next())
        .collect();
    let query_lower: String = query.trim().chars().flat_map(char::to_lowercase).collect();
    if query_lower == ident_acronym {
        let unmatched_chars = ident_chars.saturating_sub(ident_acronym.chars().count());
        let score = compute_score(0, unmatched_chars);
        best = Some(best.map_or(score, |prev| prev.max(score)));
    }

    best
}

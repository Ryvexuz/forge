//! Command-palette fuzzy subsequence matcher.
//!
//! Uses affine-gap dynamic programming over `(query char, candidate char)` with
//! `O(n * m)` time and `O(m)` rolling score memory, keeping a compact backtrack
//! matrix only up to [`MAX_QUERY_CHARS`] × [`MAX_CANDIDATE_CHARS`] chars.
//! All matching and case folding rely strictly on Rust `core` Unicode tables
//! with no OS, locale, or `unsafe` dependencies.

use std::borrow::Cow;

/// Maximum query length in Unicode scalar values supported by the matcher.
pub const MAX_QUERY_CHARS: usize = 64;
/// Maximum candidate length in Unicode scalar values supported by the matcher.
pub const MAX_CANDIDATE_CHARS: usize = 512;

/// Base score added for each matched character.
pub const MATCH_SCORE: i32 = 16;
/// Bonus added when matching immediately after the previous matched character.
pub const CONSECUTIVE_BONUS: i32 = 8;
/// Bonus added when matching after `_`, `-`, space, `/`, `.`, `:`, or a lower→Upper transition.
pub const WORD_BOUNDARY_BONUS: i32 = 10;
/// Bonus added when matching the first character of the candidate.
pub const FIRST_CHAR_BONUS: i32 = 12;
/// Penalty applied to the first skipped character of a gap between matches.
pub const GAP_START_PENALTY: i32 = -3;
/// Penalty applied to each additional skipped character extending a gap.
pub const GAP_EXTEND_PENALTY: i32 = -1;
/// Bonus added when the match is an exact prefix (`0..query_len`) of the candidate.
pub const EXACT_PREFIX_BONUS: i32 = 20;

const NEG_INF: i32 = i32::MIN / 4;

// Backtrack bitflags stored per `(i, j)` cell (1 byte per cell, max 32 KiB).
// Unset bit 0 means `M` came from `M[i-1][j-1]`; set means from `G[i-1][j-1]`.
// Unset bit 1 means `G` started from `M[i][j-1]`; set means extended `G[i][j-1]`.
const BT_M_FROM_GAP: u8 = 0b01;
const BT_G_EXTEND: u8 = 0b10;

/// Result of a successful fuzzy match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// Total match score (higher is better).
    pub score: i32,
    /// Strictly increasing Unicode char indices into the candidate.
    pub positions: Vec<usize>,
}

#[inline]
fn is_word_boundary(prev: char, curr: char) -> bool {
    matches!(prev, '_' | '-' | ' ' | '/' | '.' | ':')
        || (prev.is_lowercase() && curr.is_uppercase())
}

#[inline]
fn position_bonus(cand: &[char], j: usize) -> i32 {
    if j == 0 {
        FIRST_CHAR_BONUS
    } else if is_word_boundary(cand[j - 1], cand[j]) {
        WORD_BOUNDARY_BONUS
    } else {
        0
    }
}

#[inline]
fn chars_match(q: char, c: char, case_sensitive: bool) -> bool {
    if case_sensitive {
        q == c
    } else if q.is_ascii() && c.is_ascii() {
        q.eq_ignore_ascii_case(&c)
    } else {
        q.to_lowercase().eq(c.to_lowercase())
    }
}

fn exact_prefix_score(query: &[char], cand: &[char], case_sensitive: bool) -> Option<i32> {
    if query.len() > cand.len() {
        return None;
    }
    let mut total = 0i32;
    for (i, (&q, &c)) in query.iter().zip(cand.iter()).enumerate() {
        if !chars_match(q, c, case_sensitive) {
            return None;
        }
        total += MATCH_SCORE + position_bonus(cand, i);
        if i > 0 {
            total += CONSECUTIVE_BONUS;
        }
    }
    Some(total + EXACT_PREFIX_BONUS)
}

/// Scores a fuzzy subsequence match of `query` against `candidate`.
///
/// Uses smart-case: if `query` contains any uppercase character, matching is
/// case-sensitive; otherwise matching is case-insensitive.
///
/// - An empty query matches every candidate with score `0` and empty positions.
/// - Queries longer than [`MAX_QUERY_CHARS`] chars, candidates longer than
///   [`MAX_CANDIDATE_CHARS`] chars, or queries longer than the candidate return `None`.
/// - Returned `positions` are strictly increasing Unicode char indices into `candidate`.
pub fn score(query: &str, candidate: &str) -> Option<Match> {
    if query.is_empty() {
        return Some(Match {
            score: 0,
            positions: Vec::new(),
        });
    }

    let query_chars: Vec<char> = query.chars().take(MAX_QUERY_CHARS + 1).collect();
    let n = query_chars.len();
    if n > MAX_QUERY_CHARS {
        return None;
    }

    let cand_chars: Vec<char> = candidate.chars().take(MAX_CANDIDATE_CHARS + 1).collect();
    let m = cand_chars.len();
    if m > MAX_CANDIDATE_CHARS || n > m {
        return None;
    }

    let case_sensitive = query_chars.iter().any(|c| c.is_uppercase());
    let prefix_candidate = exact_prefix_score(&query_chars, &cand_chars, case_sensitive);

    // O(m) rolling score buffers and bounded n * m backtrack matrix.
    let mut prev_m = vec![NEG_INF; m];
    let mut prev_g = vec![NEG_INF; m];
    let mut curr_m = vec![NEG_INF; m];
    let mut curr_g = vec![NEG_INF; m];
    let mut bt = vec![0u8; n * m];

    let mut row_matched = false;
    for (j, &c) in cand_chars.iter().enumerate() {
        if chars_match(query_chars[0], c, case_sensitive) {
            curr_m[j] = MATCH_SCORE + position_bonus(&cand_chars, j);
            row_matched = true;
        }
        if j > 0 {
            let start = prev_or_curr_gap(curr_m[j - 1], GAP_START_PENALTY);
            let extend = prev_or_curr_gap(curr_g[j - 1], GAP_EXTEND_PENALTY);
            if start >= extend {
                curr_g[j] = start;
            } else {
                curr_g[j] = extend;
                bt[j] |= BT_G_EXTEND;
            }
        }
    }
    if !row_matched {
        return None;
    }

    for (i, &q) in query_chars.iter().enumerate().skip(1) {
        std::mem::swap(&mut prev_m, &mut curr_m);
        std::mem::swap(&mut prev_g, &mut curr_g);
        curr_m.fill(NEG_INF);
        curr_g.fill(NEG_INF);

        let row_offset = i * m;
        row_matched = false;

        for j in i..m {
            let cell_idx = row_offset + j;
            if chars_match(q, cand_chars[j], case_sensitive) {
                let base = MATCH_SCORE + position_bonus(&cand_chars, j);
                let from_match = if prev_m[j - 1] > NEG_INF {
                    prev_m[j - 1] + base + CONSECUTIVE_BONUS
                } else {
                    NEG_INF
                };
                let from_gap = if prev_g[j - 1] > NEG_INF {
                    prev_g[j - 1] + base
                } else {
                    NEG_INF
                };
                if from_match >= from_gap {
                    if from_match > NEG_INF {
                        curr_m[j] = from_match;
                        row_matched = true;
                    }
                } else {
                    curr_m[j] = from_gap;
                    bt[cell_idx] |= BT_M_FROM_GAP;
                    row_matched = true;
                }
            }

            let start = prev_or_curr_gap(curr_m[j - 1], GAP_START_PENALTY);
            let extend = prev_or_curr_gap(curr_g[j - 1], GAP_EXTEND_PENALTY);
            if start >= extend {
                curr_g[j] = start;
            } else {
                curr_g[j] = extend;
                bt[cell_idx] |= BT_G_EXTEND;
            }
        }

        if !row_matched {
            return None;
        }
    }

    let mut best_j = None;
    let mut best_score = NEG_INF;
    for (j, &s) in curr_m.iter().enumerate().skip(n - 1) {
        if s > best_score {
            best_score = s;
            best_j = Some(j);
        }
    }

    let end_j = best_j?;

    // Check whether the exact prefix match beats (or equals) the DP result.
    // This matters when a later word boundary would otherwise outweigh the
    // un-bonused prefix before EXACT_PREFIX_BONUS is applied.
    if let Some(prefix_score) = prefix_candidate
        && prefix_score >= best_score
    {
        return Some(Match {
            score: prefix_score,
            positions: (0..n).collect(),
        });
    }

    // Backtrack from `(n - 1, end_j)` in match state.
    let mut positions = Vec::with_capacity(n);
    let mut i = n - 1;
    let mut j = end_j;
    let mut in_match = true;

    loop {
        let cell = bt[i * m + j];
        if in_match {
            positions.push(j);
            if i == 0 {
                break;
            }
            in_match = (cell & BT_M_FROM_GAP) == 0;
            i -= 1;
            j -= 1;
        } else {
            in_match = (cell & BT_G_EXTEND) == 0;
            j -= 1;
        }
    }
    positions.reverse();

    Some(Match {
        score: best_score,
        positions,
    })
}

#[inline]
fn prev_or_curr_gap(prev_score: i32, penalty: i32) -> i32 {
    if prev_score > NEG_INF {
        prev_score + penalty
    } else {
        NEG_INF
    }
}

/// Scores, sorts, and truncates `candidates` matching `query`.
///
/// Matches are ordered deterministically by:
/// 1. Score descending
/// 2. Shorter candidate (in Unicode scalar values) ascending
/// 3. Original index in `candidates` ascending
///
/// Over-length candidates (beyond [`MAX_CANDIDATE_CHARS`] chars) are skipped.
pub fn rank<'a>(query: &str, candidates: &'a [&'a str], limit: usize) -> Vec<(usize, Match)> {
    if limit == 0 || candidates.is_empty() {
        return Vec::new();
    }

    let mut scored: Vec<(usize, usize, Match)> = Vec::new();
    for (idx, &candidate) in candidates.iter().enumerate() {
        if let Some(m) = score(query, candidate) {
            scored.push((idx, candidate.chars().count(), m));
        }
    }

    scored.sort_by(|(idx_a, len_a, m_a), (idx_b, len_b, m_b)| {
        m_b.score
            .cmp(&m_a.score)
            .then_with(|| len_a.cmp(len_b))
            .then_with(|| idx_a.cmp(idx_b))
    });
    scored.truncate(limit);

    scored.into_iter().map(|(idx, _, m)| (idx, m)).collect()
}

/// Wraps matched character runs in `candidate` with `open` and `close`.
///
/// Adjacent matched positions are merged into a single wrapped run. Any
/// out-of-bounds indices are ignored safely without panicking. Unsorted or
/// duplicate position slices are normalized automatically.
pub fn highlight(candidate: &str, positions: &[usize], open: &str, close: &str) -> String {
    if positions.is_empty() || candidate.is_empty() {
        return candidate.to_owned();
    }

    let is_strictly_increasing = positions.windows(2).all(|w| w[0] < w[1]);
    let normalized: Cow<'_, [usize]> = if is_strictly_increasing {
        Cow::Borrowed(positions)
    } else {
        let mut copy = positions.to_vec();
        copy.sort_unstable();
        copy.dedup();
        Cow::Owned(copy)
    };

    let mut out = String::with_capacity(candidate.len());
    let mut pos_idx = 0usize;
    let mut in_run = false;

    for (char_idx, ch) in candidate.chars().enumerate() {
        while pos_idx < normalized.len() && normalized[pos_idx] < char_idx {
            pos_idx += 1;
        }
        let is_matched = pos_idx < normalized.len() && normalized[pos_idx] == char_idx;
        if is_matched {
            if !in_run {
                out.push_str(open);
                in_run = true;
            }
            pos_idx += 1;
        } else if in_run {
            out.push_str(close);
            in_run = false;
        }
        out.push(ch);
    }

    if in_run {
        out.push_str(close);
    }

    out
}

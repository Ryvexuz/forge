//! Fuzzy subsequence matcher and ranker inspired by fzf v2.
//!
//! Uses a Smith-Waterman-style dynamic program with affine gap penalties over
//! `(query x candidate)` character grids to find optimal match positions and
//! scores. Candidates longer than [`MAX_DP_CANDIDATE_CHARS`] fall back to a
//! linear-time greedy matcher scored with the same model.

/// Maximum candidate length (in Unicode scalar values) handled by the full DP
/// matrix. Longer candidates fall back to greedy matching.
pub const MAX_DP_CANDIDATE_CHARS: usize = 1024;

/// Base score awarded for every matched character.
pub const SCORE_MATCH: i32 = 16;

/// Bonus awarded for matching a character immediately after the previous match.
///
/// Strictly greater than `BONUS_PATH_SEPARATOR + PENALTY_GAP_START` so a
/// consecutive match always beats skipping characters to reach a boundary.
pub const BONUS_CONSECUTIVE: i32 = 8;

/// Bonus awarded for matching the first character of a candidate string.
pub const BONUS_START: i32 = 10;

/// Bonus awarded for matching a character immediately after `/` or `\`.
pub const BONUS_PATH_SEPARATOR: i32 = 9;

/// Bonus awarded for matching a character immediately after a word delimiter
/// (whitespace or punctuation).
pub const BONUS_BOUNDARY: i32 = 8;

/// Bonus awarded for matching a camelCase transition (lowercase to uppercase)
/// or a non-digit to ASCII digit transition.
pub const BONUS_CAMEL_CASE: i32 = 7;

/// Multiplier applied to the boundary bonus of the first matched query char.
pub const BONUS_FIRST_CHAR_MULTIPLIER: i32 = 2;

/// Penalty applied when starting a gap between two matched characters.
pub const PENALTY_GAP_START: i32 = -3;

/// Penalty applied for each additional skipped character extending a gap.
pub const PENALTY_GAP_EXTENSION: i32 = -1;

/// Sentinel representing an unreachable DP state.
const NEG_INF: i32 = i32::MIN / 2;

/// Backtrack flag bits packed per `(query_idx, cand_idx)` cell.
const BT_D_FROM_GAP: u8 = 0b01;
const BT_H_FROM_GAP: u8 = 0b10;

/// Case-matching strategy for fuzzy queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaseMode {
    /// Case-insensitive unless the query contains an uppercase character.
    #[default]
    Smart,
    /// Always match case-sensitively.
    Sensitive,
    /// Always match case-insensitively.
    Insensitive,
}

/// Configuration for [`score`] and [`rank`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FuzzyOptions {
    /// Case-matching behavior.
    pub case_sensitive: CaseMode,
    /// Maximum number of ranked matches returned by [`rank`].
    ///
    /// A value of `0` yields an empty result without panicking.
    pub max_candidates: usize,
}

impl Default for FuzzyOptions {
    fn default() -> Self {
        Self {
            case_sensitive: CaseMode::Smart,
            max_candidates: usize::MAX,
        }
    }
}

/// A fuzzy match result for a single candidate string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzyMatch {
    /// Original index of the candidate in the slice passed to [`rank`].
    /// Always `0` when returned by [`score`].
    pub index: usize,
    /// Total match score (higher is better).
    pub score: i32,
    /// Strictly increasing Unicode scalar (`char`) indices in the candidate
    /// corresponding to each character of the query.
    pub positions: Vec<usize>,
}

/// Score a single `candidate` against `query`.
///
/// Returns `None` if `candidate` is empty or does not contain `query` as a
/// subsequence under `opts.case_sensitive`. An empty `query` matches every
/// non-empty candidate with score `0` and empty `positions`.
#[must_use]
pub fn score(query: &str, candidate: &str, opts: FuzzyOptions) -> Option<FuzzyMatch> {
    if candidate.is_empty() {
        return None;
    }
    if query.is_empty() {
        return Some(FuzzyMatch {
            index: 0,
            score: 0,
            positions: Vec::new(),
        });
    }

    let case_sensitive = resolve_case_sensitive(query, opts.case_sensitive);
    let query_chars: Vec<char> = query.chars().collect();
    score_with_query(0, &query_chars, candidate, case_sensitive)
}

/// Rank `candidates` against `query` using `opts`.
///
/// Empty candidates never match. An empty query matches every non-empty
/// candidate with score `0` while preserving input order. Non-empty queries
/// return matches sorted deterministically by:
/// 1. Higher `score`
/// 2. Shorter candidate length (in Unicode scalar values)
/// 3. Lower original `index`
///
/// At most `opts.max_candidates` matches are returned (after sorting).
#[must_use]
pub fn rank(query: &str, candidates: &[&str], opts: FuzzyOptions) -> Vec<FuzzyMatch> {
    if opts.max_candidates == 0 || candidates.is_empty() {
        return Vec::new();
    }

    if query.is_empty() {
        let mut results = Vec::new();
        for (index, &candidate) in candidates.iter().enumerate() {
            if candidate.is_empty() {
                continue;
            }
            results.push(FuzzyMatch {
                index,
                score: 0,
                positions: Vec::new(),
            });
            if results.len() >= opts.max_candidates {
                break;
            }
        }
        return results;
    }

    let case_sensitive = resolve_case_sensitive(query, opts.case_sensitive);
    let query_chars: Vec<char> = query.chars().collect();

    let mut scored: Vec<(usize, FuzzyMatch)> = Vec::new();
    for (index, &candidate) in candidates.iter().enumerate() {
        if candidate.is_empty() {
            continue;
        }
        if let Some(m) = score_with_query(index, &query_chars, candidate, case_sensitive) {
            let char_len = candidate.chars().count();
            scored.push((char_len, m));
        }
    }

    scored.sort_by(|(len_a, a), (len_b, b)| {
        b.score
            .cmp(&a.score)
            .then_with(|| len_a.cmp(len_b))
            .then_with(|| a.index.cmp(&b.index))
    });

    if scored.len() > opts.max_candidates {
        scored.truncate(opts.max_candidates);
    }

    scored.into_iter().map(|(_, m)| m).collect()
}

/// Shared internal scoring path used by both [`score`] and [`rank`].
fn score_with_query(
    index: usize,
    query_chars: &[char],
    candidate: &str,
    case_sensitive: bool,
) -> Option<FuzzyMatch> {
    if !is_subsequence_str(query_chars, candidate, case_sensitive) {
        return None;
    }

    let cand_chars: Vec<char> = candidate.chars().collect();
    if query_chars.len() > cand_chars.len() {
        return None;
    }

    let (match_score, positions) = if cand_chars.len() <= MAX_DP_CANDIDATE_CHARS {
        match_dp(query_chars, &cand_chars, case_sensitive)
    } else {
        match_greedy(query_chars, &cand_chars, case_sensitive)
    }?;

    Some(FuzzyMatch {
        index,
        score: match_score,
        positions,
    })
}

/// Determine whether matching should be case-sensitive.
#[inline]
fn resolve_case_sensitive(query: &str, mode: CaseMode) -> bool {
    match mode {
        CaseMode::Smart => query.chars().any(char::is_uppercase),
        CaseMode::Sensitive => true,
        CaseMode::Insensitive => false,
    }
}

/// Compare two characters under the resolved case-sensitivity mode.
#[inline]
fn chars_equal(qc: char, cc: char, case_sensitive: bool) -> bool {
    if qc == cc {
        return true;
    }
    if case_sensitive {
        return false;
    }
    if qc.is_ascii() && cc.is_ascii() {
        return qc.eq_ignore_ascii_case(&cc);
    }
    qc.to_lowercase().eq(cc.to_lowercase())
}

/// Fast zero-allocation subsequence pre-filter over a candidate `&str`.
fn is_subsequence_str(query: &[char], candidate: &str, case_sensitive: bool) -> bool {
    let mut qi = 0usize;
    let qlen = query.len();
    if qlen == 0 {
        return true;
    }
    for cc in candidate.chars() {
        if chars_equal(query[qi], cc, case_sensitive) {
            qi += 1;
            if qi == qlen {
                return true;
            }
        }
    }
    false
}

/// Compute the positional bonus for `curr` given the immediately preceding char.
#[inline]
fn char_bonus(prev: Option<char>, curr: char) -> i32 {
    let Some(p) = prev else {
        return BONUS_START;
    };
    if p == '/' || p == '\\' {
        return BONUS_PATH_SEPARATOR;
    }
    if !p.is_alphanumeric() {
        return BONUS_BOUNDARY;
    }
    if (p.is_lowercase() && curr.is_uppercase()) || (!p.is_ascii_digit() && curr.is_ascii_digit()) {
        return BONUS_CAMEL_CASE;
    }
    0
}

/// Smith-Waterman-style DP with affine gap penalties and optimal backtracking.
///
/// Precondition: `query` is a non-empty subsequence of `cand` and
/// `cand.len() <= MAX_DP_CANDIDATE_CHARS`.
fn match_dp(query: &[char], cand: &[char], case_sensitive: bool) -> Option<(i32, Vec<usize>)> {
    let m = query.len();
    let n = cand.len();
    if m == 0 || n == 0 || m > n {
        return None;
    }

    let mut bonuses = Vec::with_capacity(n);
    let mut prev_char: Option<char> = None;
    for &c in cand {
        bonuses.push(char_bonus(prev_char, c));
        prev_char = Some(c);
    }

    // D: best score ending with query[i] matched at cand[j].
    // H: best score ending with query[i] matched at some k < j (inside a gap).
    let mut prev_d = vec![NEG_INF; n];
    let mut curr_d = vec![NEG_INF; n];
    let mut prev_h = vec![NEG_INF; n];
    let mut curr_h = vec![NEG_INF; n];
    let mut backtrack = vec![0u8; m * n];

    // Row 0: match first query character.
    let q0 = query[0];
    for j in 0..n {
        if chars_equal(q0, cand[j], case_sensitive) {
            prev_d[j] =
                SCORE_MATCH.saturating_add(bonuses[j].saturating_mul(BONUS_FIRST_CHAR_MULTIPLIER));
        }
        if j > 0 {
            let from_d = if prev_d[j - 1] != NEG_INF {
                prev_d[j - 1].saturating_add(PENALTY_GAP_START)
            } else {
                NEG_INF
            };
            let from_h = if prev_h[j - 1] != NEG_INF {
                prev_h[j - 1].saturating_add(PENALTY_GAP_EXTENSION)
            } else {
                NEG_INF
            };
            if from_d != NEG_INF || from_h != NEG_INF {
                if from_d >= from_h {
                    prev_h[j] = from_d;
                } else {
                    prev_h[j] = from_h;
                    backtrack[j] |= BT_H_FROM_GAP;
                }
            }
        }
    }

    // Rows 1..m.
    for (i, &qi) in query.iter().enumerate().skip(1) {
        curr_d.fill(NEG_INF);
        curr_h.fill(NEG_INF);
        let row_offset = i * n;

        for j in i..n {
            if chars_equal(qi, cand[j], case_sensitive) {
                let b = bonuses[j];
                let from_d = if prev_d[j - 1] != NEG_INF {
                    prev_d[j - 1]
                        .saturating_add(SCORE_MATCH)
                        .saturating_add(b.max(BONUS_CONSECUTIVE))
                } else {
                    NEG_INF
                };
                let from_h = if prev_h[j - 1] != NEG_INF {
                    prev_h[j - 1].saturating_add(SCORE_MATCH).saturating_add(b)
                } else {
                    NEG_INF
                };
                if from_d != NEG_INF || from_h != NEG_INF {
                    if from_d >= from_h {
                        curr_d[j] = from_d;
                    } else {
                        curr_d[j] = from_h;
                        backtrack[row_offset + j] |= BT_D_FROM_GAP;
                    }
                }
            }

            if j > i {
                let from_d = if curr_d[j - 1] != NEG_INF {
                    curr_d[j - 1].saturating_add(PENALTY_GAP_START)
                } else {
                    NEG_INF
                };
                let from_h = if curr_h[j - 1] != NEG_INF {
                    curr_h[j - 1].saturating_add(PENALTY_GAP_EXTENSION)
                } else {
                    NEG_INF
                };
                if from_d != NEG_INF || from_h != NEG_INF {
                    if from_d >= from_h {
                        curr_h[j] = from_d;
                    } else {
                        curr_h[j] = from_h;
                        backtrack[row_offset + j] |= BT_H_FROM_GAP;
                    }
                }
            }
        }

        std::mem::swap(&mut prev_d, &mut curr_d);
        std::mem::swap(&mut prev_h, &mut curr_h);
    }

    // Select the best ending position in the final row (earliest wins ties).
    let mut best_score = NEG_INF;
    let mut best_j = 0usize;
    for (j, &s) in prev_d.iter().enumerate().skip(m - 1) {
        if s > best_score {
            best_score = s;
            best_j = j;
        }
    }

    if best_score == NEG_INF {
        return None;
    }

    // Backtrack from (m - 1, best_j) in the match state.
    let mut positions = Vec::with_capacity(m);
    let mut i = m - 1;
    let mut j = best_j;
    let mut in_gap = false;

    loop {
        let flags = backtrack[i * n + j];
        if in_gap {
            in_gap = (flags & BT_H_FROM_GAP) != 0;
            if j == 0 {
                return None;
            }
            j -= 1;
        } else {
            positions.push(j);
            if i == 0 {
                break;
            }
            in_gap = (flags & BT_D_FROM_GAP) != 0;
            i -= 1;
            if j == 0 {
                return None;
            }
            j -= 1;
        }
    }

    positions.reverse();
    Some((best_score, positions))
}

/// Linear-time greedy fallback for candidates exceeding [`MAX_DP_CANDIDATE_CHARS`].
///
/// Computes both the earliest forward match and a backward-tightened match,
/// returning whichever scores higher (preferring the forward match on ties so
/// prefix matches are preserved).
fn match_greedy(query: &[char], cand: &[char], case_sensitive: bool) -> Option<(i32, Vec<usize>)> {
    let m = query.len();
    if m == 0 || m > cand.len() {
        return None;
    }

    let mut forward = Vec::with_capacity(m);
    let mut qi = 0usize;
    for (ci, &cc) in cand.iter().enumerate() {
        if chars_equal(query[qi], cc, case_sensitive) {
            forward.push(ci);
            qi += 1;
            if qi == m {
                break;
            }
        }
    }
    if forward.len() != m {
        return None;
    }

    let forward_score = score_positions(cand, &forward);

    // Tighten positions rightward within the matched span ending at forward[m - 1].
    let mut tightened = forward.clone();
    let mut limit = tightened[m - 1];
    for idx in (0..m).rev() {
        let qc = query[idx];
        let lower = tightened[idx];
        let mut best = lower;
        let mut ci = limit;
        loop {
            if chars_equal(qc, cand[ci], case_sensitive) {
                best = ci;
                break;
            }
            if ci == lower {
                break;
            }
            ci -= 1;
        }
        tightened[idx] = best;
        if idx > 0 {
            limit = best - 1;
        }
    }

    if tightened != forward {
        let tightened_score = score_positions(cand, &tightened);
        if tightened_score > forward_score {
            return Some((tightened_score, tightened));
        }
    }

    Some((forward_score, forward))
}

/// Score an explicit, strictly increasing sequence of match `positions`.
fn score_positions(cand: &[char], positions: &[usize]) -> i32 {
    let mut total: i32 = 0;
    let mut prev_pos: Option<usize> = None;

    for (i, &pos) in positions.iter().enumerate() {
        let prev_char = if pos == 0 { None } else { Some(cand[pos - 1]) };
        let b = char_bonus(prev_char, cand[pos]);

        total = total.saturating_add(SCORE_MATCH);
        if i == 0 {
            total = total.saturating_add(b.saturating_mul(BONUS_FIRST_CHAR_MULTIPLIER));
        } else if let Some(prev) = prev_pos {
            let gap = pos - prev - 1;
            if gap == 0 {
                total = total.saturating_add(b.max(BONUS_CONSECUTIVE));
            } else {
                total = total.saturating_add(PENALTY_GAP_START);
                if gap > 1 {
                    let ext = i32::try_from(gap - 1).unwrap_or(i32::MAX / 4);
                    total = total.saturating_add(PENALTY_GAP_EXTENSION.saturating_mul(ext));
                }
                total = total.saturating_add(b);
            }
        }
        prev_pos = Some(pos);
    }

    total
}

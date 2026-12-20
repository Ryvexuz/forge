//! Levenshtein, Optimal String Alignment (restricted Damerau-Levenshtein),
//! bounded Levenshtein (Ukkonen band), normalized similarity, and edit script
//! computation over Unicode scalar values (`char`).
//!
//! All distance functions strip the common prefix and suffix on `&str` without
//! allocating and run DP over `O(min(n, m))` memory. `edit_script` builds the
//! full suffix DP matrix only for the stripped middle segment and enforces
//! [`MAX_EDIT_SCRIPT_LEN`] per input side before stripping.

use std::fmt;

/// Maximum allowed length (in Unicode scalar values) for each input to [`edit_script`].
pub const MAX_EDIT_SCRIPT_LEN: usize = 4096;

/// Error returned when an input violates edit-distance constraints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditError {
    /// One or both inputs exceeded [`MAX_EDIT_SCRIPT_LEN`] Unicode scalar values.
    TooLong {
        /// The enforced per-side character limit.
        max_len: usize,
    },
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EditError::TooLong { max_len } => {
                write!(
                    f,
                    "input exceeds maximum edit_script length of {max_len} chars"
                )
            }
        }
    }
}

impl std::error::Error for EditError {}

/// A single character-level edit operation transforming source string `a` into target string `b`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditOp {
    /// Keep the unchanged character from both `a` and `b`.
    Keep(char),
    /// Insert a character from `b`.
    Insert(char),
    /// Delete a character from `a`.
    Delete(char),
    /// Replace the first character (from `a`) with the second (from `b`).
    Substitute(char, char),
}

/// Splits `a` and `b` into `(common_prefix, a_mid, b_mid, common_suffix)` on char boundaries.
fn strip_common_affixes<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str, &'a str, &'a str) {
    let mut prefix_bytes = 0;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca == cb {
            prefix_bytes += ca.len_utf8();
        } else {
            break;
        }
    }
    let prefix = &a[..prefix_bytes];
    let a = &a[prefix_bytes..];
    let b = &b[prefix_bytes..];

    let mut suffix_bytes = 0;
    for (ca, cb) in a.chars().rev().zip(b.chars().rev()) {
        if ca == cb {
            suffix_bytes += ca.len_utf8();
        } else {
            break;
        }
    }
    let suffix = &a[a.len() - suffix_bytes..];
    let a_mid = &a[..a.len() - suffix_bytes];
    let b_mid = &b[..b.len() - suffix_bytes];
    (prefix, a_mid, b_mid, suffix)
}

/// Returns `Some(char_count)` if `s` has at most `limit` Unicode scalar values, else `None`.
fn bounded_char_count(s: &str, limit: usize) -> Option<usize> {
    let mut count = 0;
    for _ in s.chars() {
        count += 1;
        if count > limit {
            return None;
        }
    }
    Some(count)
}

/// Computes the Levenshtein edit distance between `a` and `b` over Unicode scalar values.
///
/// Uses prefix/suffix stripping and two rolling rows with `O(min(n, m))` memory.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let (_, a, b, _) = strip_common_affixes(a, b);
    let a_len = a.chars().count();
    let b_len = b.chars().count();
    if a_len == 0 {
        return b_len;
    }
    if b_len == 0 {
        return a_len;
    }

    let (long, short, short_len) = if a_len >= b_len {
        (a, b, b_len)
    } else {
        (b, a, a_len)
    };

    let short_chars: Vec<char> = short.chars().collect();
    let mut prev: Vec<usize> = (0..=short_len).collect();
    let mut curr: Vec<usize> = vec![0; short_len + 1];

    for (i, ca) in long.chars().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in short_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            let del = prev[j + 1] + 1;
            let ins = curr[j] + 1;
            let sub = prev[j] + cost;
            curr[j + 1] = del.min(ins).min(sub);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[short_len]
}

/// Computes the Optimal String Alignment (restricted Damerau-Levenshtein) distance between `a`
/// and `b` over Unicode scalar values.
///
/// Allows single-character insertion, deletion, substitution, and transposition of two adjacent
/// characters (each with cost 1), under the OSA restriction that no substring is edited more than
/// once. Uses prefix/suffix stripping and rolling rows with `O(min(n, m))` memory.
pub fn osa_distance(a: &str, b: &str) -> usize {
    let (_, a, b, _) = strip_common_affixes(a, b);
    let a_len = a.chars().count();
    let b_len = b.chars().count();
    if a_len == 0 {
        return b_len;
    }
    if b_len == 0 {
        return a_len;
    }

    let (long, short, short_len) = if a_len >= b_len {
        (a, b, b_len)
    } else {
        (b, a, a_len)
    };

    let short_chars: Vec<char> = short.chars().collect();
    let mut prev2: Vec<usize> = vec![0; short_len + 1];
    let mut prev: Vec<usize> = (0..=short_len).collect();
    let mut curr: Vec<usize> = vec![0; short_len + 1];

    let mut prev_ca: Option<char> = None;
    for (i, ca) in long.chars().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in short_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            let del = prev[j + 1] + 1;
            let ins = curr[j] + 1;
            let sub = prev[j] + cost;
            let mut best = del.min(ins).min(sub);
            if let Some(pca) = prev_ca
                && j > 0
                && pca == cb
                && ca == short_chars[j - 1]
            {
                best = best.min(prev2[j - 1] + 1);
            }
            curr[j + 1] = best;
        }
        prev_ca = Some(ca);
        std::mem::swap(&mut prev2, &mut prev);
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[short_len]
}

/// Computes the Levenshtein distance between `a` and `b` if it is at most `max`, otherwise `None`.
///
/// Uses prefix/suffix stripping, length-difference pruning, an Ukkonen diagonal band restricted
/// to cells that can lie on a path of cost `<= max`, and per-row early exit with two rolling rows
/// of `O(min(n, m))` memory.
pub fn bounded_levenshtein(a: &str, b: &str, max: usize) -> Option<usize> {
    let (_, a, b, _) = strip_common_affixes(a, b);
    let a_len = a.chars().count();
    let b_len = b.chars().count();
    if a_len == 0 {
        return (b_len <= max).then_some(b_len);
    }
    if b_len == 0 {
        return (a_len <= max).then_some(a_len);
    }
    if a_len.abs_diff(b_len) > max {
        return None;
    }
    if max == 0 {
        return None;
    }

    let (long, long_len, short, short_len) = if a_len >= b_len {
        (a, a_len, b, b_len)
    } else {
        (b, b_len, a, a_len)
    };

    // Any edit distance between `long` and `short` is at most `long_len`.
    let k = max.min(long_len);
    let d_len = long_len - short_len;
    // Any path of cost <= k satisfies D = I + d_len and D + I <= k, so:
    //   I <= (k - d_len) / 2   and   D <= d_len + (k - d_len) / 2.
    let max_ins = (k - d_len) / 2;
    let max_del = d_len + max_ins;
    let inf = long_len.saturating_add(1);

    let short_chars: Vec<char> = short.chars().collect();
    let mut prev: Vec<usize> = vec![inf; short_len + 1];
    let mut curr: Vec<usize> = vec![inf; short_len + 1];

    let init_end = max_ins.min(short_len);
    for (j, slot) in prev.iter_mut().enumerate().take(init_end + 1) {
        *slot = j;
    }

    for (idx, ca) in long.chars().enumerate() {
        let i = idx + 1;
        let j_min = i.saturating_sub(max_del).max(1);
        let j_max = i.saturating_add(max_ins).min(short_len);

        curr[j_min - 1] = if j_min == 1 && i <= k { i } else { inf };
        if j_max < short_len {
            curr[j_max + 1] = inf;
        }

        let mut row_min = curr[j_min - 1];
        for j in j_min..=j_max {
            let cb = short_chars[j - 1];
            let cost = usize::from(ca != cb);
            let del = prev[j].saturating_add(1);
            let ins = curr[j - 1].saturating_add(1);
            let sub = prev[j - 1].saturating_add(cost);
            let val = del.min(ins).min(sub);
            curr[j] = val;
            if val < row_min {
                row_min = val;
            }
        }

        if row_min > k {
            return None;
        }

        std::mem::swap(&mut prev, &mut curr);
    }

    let dist = prev[short_len];
    (dist <= max).then_some(dist)
}

/// Computes normalized Levenshtein similarity in `[0.0, 1.0]`.
///
/// Defined as `1.0 - levenshtein(a, b) / max(len(a), len(b))` over Unicode scalar values, with
/// two empty strings returning `1.0`.
pub fn normalized_similarity(a: &str, b: &str) -> f64 {
    let max_len = a.chars().count().max(b.chars().count());
    if max_len == 0 {
        return 1.0;
    }
    let dist = levenshtein(a, b);
    (1.0 - (dist as f64) / (max_len as f64)).clamp(0.0, 1.0)
}

/// Computes a minimum-cost edit script transforming `a` into `b` over Unicode scalar values.
///
/// Rejects inputs where either `a` or `b` exceeds [`MAX_EDIT_SCRIPT_LEN`] characters with
/// [`EditError::TooLong`]. Common prefix and suffix characters are emitted as [`EditOp::Keep`]
/// without entering the DP matrix. At every optimal tie while walking left-to-right, operations
/// are chosen in deterministic priority order: `Keep`, `Substitute`, `Delete`, `Insert`.
pub fn edit_script(a: &str, b: &str) -> Result<Vec<EditOp>, EditError> {
    if bounded_char_count(a, MAX_EDIT_SCRIPT_LEN).is_none()
        || bounded_char_count(b, MAX_EDIT_SCRIPT_LEN).is_none()
    {
        return Err(EditError::TooLong {
            max_len: MAX_EDIT_SCRIPT_LEN,
        });
    }

    let (prefix, a_mid_str, b_mid_str, suffix) = strip_common_affixes(a, b);
    let prefix_len = prefix.chars().count();
    let suffix_len = suffix.chars().count();
    let a_mid: Vec<char> = a_mid_str.chars().collect();
    let b_mid: Vec<char> = b_mid_str.chars().collect();
    let m = a_mid.len();
    let n = b_mid.len();

    let mut ops = Vec::with_capacity(prefix_len + m.max(n) + suffix_len);
    ops.extend(prefix.chars().map(EditOp::Keep));

    if m == 0 {
        ops.extend(b_mid.into_iter().map(EditOp::Insert));
    } else if n == 0 {
        ops.extend(a_mid.into_iter().map(EditOp::Delete));
    } else {
        // Suffix DP: dp[i * cols + j] = Levenshtein distance from a_mid[i..] to b_mid[j..].
        // Since m, n <= MAX_EDIT_SCRIPT_LEN (4096), every entry fits in u16 without overflow.
        let cols = n + 1;
        let mut dp = vec![0u16; (m + 1) * cols];
        for i in 0..=m {
            dp[i * cols + n] = (m - i) as u16;
        }
        for j in 0..=n {
            dp[m * cols + j] = (n - j) as u16;
        }
        for i in (0..m).rev() {
            let ca = a_mid[i];
            for j in (0..n).rev() {
                let cb = b_mid[j];
                let cost = u16::from(ca != cb);
                let diag = dp[(i + 1) * cols + (j + 1)] + cost;
                let del = dp[(i + 1) * cols + j] + 1;
                let ins = dp[i * cols + (j + 1)] + 1;
                dp[i * cols + j] = diag.min(del).min(ins);
            }
        }

        let mut i = 0;
        let mut j = 0;
        while i < m || j < n {
            if i < m && j < n {
                let cur = dp[i * cols + j];
                let ca = a_mid[i];
                let cb = b_mid[j];
                if ca == cb && dp[(i + 1) * cols + (j + 1)] == cur {
                    ops.push(EditOp::Keep(ca));
                    i += 1;
                    j += 1;
                } else if ca != cb && dp[(i + 1) * cols + (j + 1)] + 1 == cur {
                    ops.push(EditOp::Substitute(ca, cb));
                    i += 1;
                    j += 1;
                } else if dp[(i + 1) * cols + j] + 1 == cur {
                    ops.push(EditOp::Delete(ca));
                    i += 1;
                } else {
                    ops.push(EditOp::Insert(cb));
                    j += 1;
                }
            } else if i < m {
                ops.push(EditOp::Delete(a_mid[i]));
                i += 1;
            } else {
                ops.push(EditOp::Insert(b_mid[j]));
                j += 1;
            }
        }
    }

    ops.extend(suffix.chars().map(EditOp::Keep));
    Ok(ops)
}

//! Myers O(ND) sequence diff with linear-space middle-snake recursion and
//! GNU-style unified hunks.
//!
//! The core [`diff`] works on any `T: Eq` slice and always returns a minimal
//! edit script (fewest `Delete` + `Insert` edits). Within every run of
//! consecutive changes, deletions are emitted before insertions so the output
//! is deterministic regardless of which minimal alignment the search found.
//!
//! Line diffing ([`diff_lines`], [`unified`]) splits text with
//! [`split_lines`]: each line keeps its `'\n'` terminator, so `"a\n"` and
//! `"a"` differ, and `"\r\n"` is ordinary content (no CRLF normalisation).

use std::fmt;

/// Largest accepted context width for [`unified`].
pub const MAX_CONTEXT: usize = 10_000;
/// Largest accepted input length (elements or lines) for checked entry points.
pub const MAX_INPUT_LEN: usize = 1_000_000;

/// One step of an edit script turning `a` into `b`.
///
/// Indices are 0-based positions into the original `a` and `b` slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Edit {
    /// `a[a] == b[b]` is kept.
    Equal { a: usize, b: usize },
    /// `a[a]` is removed.
    Delete { a: usize },
    /// `b[b]` is inserted.
    Insert { b: usize },
}

/// A unified-diff hunk.
///
/// `a_start`/`b_start` are the numbers printed in the `@@` header: 1-based
/// line numbers of the first line of the hunk, or — when that side's length
/// is zero — the number of the line *after which* the change applies (GNU
/// rule, so an empty side before the first line prints as `0`).
///
/// `lines` holds `(' ' | '-' | '+', line)`; each line keeps its `'\n'`
/// terminator when it had one in the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub a_start: usize,
    pub a_len: usize,
    pub b_start: usize,
    pub b_len: usize,
    pub lines: Vec<(char, String)>,
}

/// Validation failures of the checked entry points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffError {
    /// `context` exceeded [`MAX_CONTEXT`].
    ContextTooLarge,
    /// An input exceeded [`MAX_INPUT_LEN`] elements.
    InputTooLarge,
}

impl fmt::Display for DiffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ContextTooLarge => write!(f, "diff context exceeds {MAX_CONTEXT} lines"),
            Self::InputTooLarge => write!(f, "diff input exceeds {MAX_INPUT_LEN} elements"),
        }
    }
}

impl std::error::Error for DiffError {}

/// Minimal edit script turning `a` into `b`.
///
/// Every element of `a` appears exactly once as `Equal` or `Delete`, every
/// element of `b` exactly once as `Equal` or `Insert`, both in increasing
/// order. No length limit is applied; use [`try_diff`] for fail-closed input
/// validation.
pub fn diff<T: Eq>(a: &[T], b: &[T]) -> Vec<Edit> {
    let mut out = Vec::with_capacity(a.len().max(b.len()));
    let cap = a.len() + b.len() + 2;
    let mut scratch = Scratch {
        forward: vec![0; 2 * cap + 1],
        backward: vec![0; 2 * cap + 1],
        offset: cap as isize,
    };
    diff_range(a, b, 0, a.len(), 0, b.len(), &mut scratch, &mut out);
    order_deletes_first(&mut out);
    out
}

/// [`diff`] with input validation: either side longer than
/// [`MAX_INPUT_LEN`] yields [`DiffError::InputTooLarge`].
pub fn try_diff<T: Eq>(a: &[T], b: &[T]) -> Result<Vec<Edit>, DiffError> {
    if a.len() > MAX_INPUT_LEN || b.len() > MAX_INPUT_LEN {
        return Err(DiffError::InputTooLarge);
    }
    Ok(diff(a, b))
}

/// Number of non-`Equal` edits in a minimal script (insert/delete distance).
pub fn edit_distance<T: Eq>(a: &[T], b: &[T]) -> usize {
    diff(a, b)
        .iter()
        .filter(|e| !matches!(e, Edit::Equal { .. }))
        .count()
}

/// Splits text into lines, each keeping its `'\n'` terminator.
///
/// `""` has no lines; `"x\n"` is one line `"x\n"`; `"x"` is one line `"x"`
/// (no terminator); `"\n"` is one empty line `"\n"`. Joining the result
/// reproduces the input exactly.
pub fn split_lines(s: &str) -> Vec<&str> {
    s.split_inclusive('\n').collect()
}

/// Minimal edit script over the lines of `a` and `b` (see [`split_lines`]).
pub fn diff_lines(a: &str, b: &str) -> Vec<Edit> {
    diff(&split_lines(a), &split_lines(b))
}

/// Unified-diff hunks with `context` unchanged lines around each change.
///
/// Change groups separated by at most `2 * context` equal lines share one
/// hunk. Identical inputs produce no hunks.
pub fn unified(a: &str, b: &str, context: usize) -> Result<Vec<Hunk>, DiffError> {
    if context > MAX_CONTEXT {
        return Err(DiffError::ContextTooLarge);
    }
    let a_lines = split_lines(a);
    let b_lines = split_lines(b);
    let edits = try_diff(&a_lines, &b_lines)?;

    // Positions of change edits in the script.
    let changes: Vec<usize> = edits
        .iter()
        .enumerate()
        .filter(|(_, e)| !matches!(e, Edit::Equal { .. }))
        .map(|(i, _)| i)
        .collect();
    let Some((&first, rest)) = changes.split_first() else {
        return Ok(Vec::new());
    };

    // Group change positions whose equal gap is <= 2 * context.
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let (mut lo, mut hi) = (first, first);
    for &c in rest {
        let gap = c - hi - 1;
        if gap <= 2 * context {
            hi = c;
        } else {
            groups.push((lo, hi));
            lo = c;
            hi = c;
        }
    }
    groups.push((lo, hi));

    // Prefix counts of a/b lines consumed before each edit position.
    let mut a_before = Vec::with_capacity(edits.len() + 1);
    let mut b_before = Vec::with_capacity(edits.len() + 1);
    let (mut ac, mut bc) = (0usize, 0usize);
    for e in &edits {
        a_before.push(ac);
        b_before.push(bc);
        match e {
            Edit::Equal { .. } => {
                ac += 1;
                bc += 1;
            }
            Edit::Delete { .. } => ac += 1,
            Edit::Insert { .. } => bc += 1,
        }
    }
    a_before.push(ac);
    b_before.push(bc);

    let mut hunks = Vec::with_capacity(groups.len());
    for (lo, hi) in groups {
        let start = lo.saturating_sub(context);
        let end = (hi + 1).saturating_add(context).min(edits.len());
        let mut lines = Vec::with_capacity(end - start);
        for e in &edits[start..end] {
            match *e {
                Edit::Equal { a, .. } => lines.push((' ', a_lines[a].to_owned())),
                Edit::Delete { a } => lines.push(('-', a_lines[a].to_owned())),
                Edit::Insert { b } => lines.push(('+', b_lines[b].to_owned())),
            }
        }
        let a_len = a_before[end] - a_before[start];
        let b_len = b_before[end] - b_before[start];
        hunks.push(Hunk {
            a_start: header_start(a_before[start], a_len),
            a_len,
            b_start: header_start(b_before[start], b_len),
            b_len,
            lines,
        });
    }
    Ok(hunks)
}

/// Renders hunks as unified-diff text (no `---`/`+++` file headers).
///
/// Each hunk starts with `@@ -a_start,a_len +b_start,b_len @@`. A line that
/// lacks a trailing `'\n'` is followed by `\ No newline at end of file`.
pub fn render_unified(hunks: &[Hunk]) -> String {
    let mut out = String::new();
    for h in hunks {
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            h.a_start, h.a_len, h.b_start, h.b_len
        ));
        for (tag, line) in &h.lines {
            out.push(*tag);
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    out
}

/// GNU header number: 1-based first line, or the preceding line when empty.
fn header_start(lines_before: usize, len: usize) -> usize {
    if len == 0 {
        lines_before
    } else {
        lines_before + 1
    }
}

struct Scratch {
    forward: Vec<isize>,
    backward: Vec<isize>,
    offset: isize,
}

/// Middle snake `(x, y) -> (u, v)` in absolute coordinates.
struct Snake {
    x: usize,
    y: usize,
    u: usize,
    v: usize,
}

#[allow(clippy::too_many_arguments)]
fn diff_range<T: Eq>(
    a: &[T],
    b: &[T],
    mut a_lo: usize,
    mut a_hi: usize,
    mut b_lo: usize,
    mut b_hi: usize,
    scratch: &mut Scratch,
    out: &mut Vec<Edit>,
) {
    // Common prefix.
    while a_lo < a_hi && b_lo < b_hi && a[a_lo] == b[b_lo] {
        out.push(Edit::Equal { a: a_lo, b: b_lo });
        a_lo += 1;
        b_lo += 1;
    }
    // Common suffix (emitted after the middle).
    let mut suffix = 0usize;
    while a_lo < a_hi && b_lo < b_hi && a[a_hi - 1] == b[b_hi - 1] {
        a_hi -= 1;
        b_hi -= 1;
        suffix += 1;
    }

    if a_lo == a_hi {
        out.extend((b_lo..b_hi).map(|b| Edit::Insert { b }));
    } else if b_lo == b_hi {
        out.extend((a_lo..a_hi).map(|a| Edit::Delete { a }));
    } else if let Some(s) = middle_snake(a, b, a_lo, a_hi, b_lo, b_hi, scratch) {
        // Both sides non-empty with no common prefix/suffix means D >= 2, and
        // each half has strictly smaller D, so the recursion terminates.
        diff_range(a, b, a_lo, s.x, b_lo, s.y, scratch, out);
        out.extend((0..s.u - s.x).map(|i| Edit::Equal {
            a: s.x + i,
            b: s.y + i,
        }));
        diff_range(a, b, s.u, a_hi, s.v, b_hi, scratch, out);
    } else {
        // Unreachable for a correct search (a D-path always exists for
        // D <= n + m); fall back to a valid, if non-minimal, script.
        debug_assert!(false, "middle snake not found");
        out.extend((a_lo..a_hi).map(|a| Edit::Delete { a }));
        out.extend((b_lo..b_hi).map(|b| Edit::Insert { b }));
    }

    out.extend((0..suffix).map(|i| Edit::Equal {
        a: a_hi + i,
        b: b_hi + i,
    }));
}

/// Myers' bidirectional search for the middle snake of an optimal path.
fn middle_snake<T: Eq>(
    a: &[T],
    b: &[T],
    a_lo: usize,
    a_hi: usize,
    b_lo: usize,
    b_hi: usize,
    scratch: &mut Scratch,
) -> Option<Snake> {
    let n = (a_hi - a_lo) as isize;
    let m = (b_hi - b_lo) as isize;
    let delta = n - m;
    let odd = delta & 1 != 0;
    let max_d = (n + m + 1) / 2;
    let off = scratch.offset;
    let fwd = &mut scratch.forward;
    let bwd = &mut scratch.backward;
    fwd[(off + 1) as usize] = 0;
    bwd[(off + 1) as usize] = 0;

    let fa = |x: isize| &a[a_lo + x as usize];
    let fb = |y: isize| &b[b_lo + y as usize];
    let ra = |x: isize| &a[a_hi - 1 - x as usize];
    let rb = |y: isize| &b[b_hi - 1 - y as usize];

    for d in 0..=max_d {
        // Forward pass on diagonals k = x - y.
        let mut k = -d;
        while k <= d {
            let i = (off + k) as usize;
            // Prefer the move from k - 1 (a deletion) unless k + 1 is
            // strictly further along.
            let mut x = if k == -d || (k != d && fwd[i - 1] < fwd[i + 1]) {
                fwd[i + 1]
            } else {
                fwd[i - 1] + 1
            };
            let mut y = x - k;
            let (x0, y0) = (x, y);
            while x < n && y < m && fa(x) == fb(y) {
                x += 1;
                y += 1;
            }
            fwd[i] = x;
            let kr = delta - k;
            if odd && kr.abs() < d && x + bwd[(off + kr) as usize] >= n {
                return Some(Snake {
                    x: a_lo + x0 as usize,
                    y: b_lo + y0 as usize,
                    u: a_lo + x as usize,
                    v: b_lo + y as usize,
                });
            }
            k += 2;
        }
        // Backward pass on reversed sequences, diagonal kr = x_r - y_r.
        let mut k = -d;
        while k <= d {
            let i = (off + k) as usize;
            let mut x = if k == -d || (k != d && bwd[i - 1] < bwd[i + 1]) {
                bwd[i + 1]
            } else {
                bwd[i - 1] + 1
            };
            let mut y = x - k;
            let (x0, y0) = (x, y);
            while x < n && y < m && ra(x) == rb(y) {
                x += 1;
                y += 1;
            }
            bwd[i] = x;
            let kf = delta - k;
            if !odd && kf >= -d && kf <= d && x + fwd[(off + kf) as usize] >= n {
                return Some(Snake {
                    x: a_lo + (n - x) as usize,
                    y: b_lo + (m - y) as usize,
                    u: a_lo + (n - x0) as usize,
                    v: b_lo + (m - y0) as usize,
                });
            }
            k += 2;
        }
    }
    None
}

/// Within each maximal run of non-`Equal` edits, moves deletions ahead of
/// insertions (stable). Both index sequences stay increasing, so the script
/// remains valid and equally short.
fn order_deletes_first(edits: &mut [Edit]) {
    let mut i = 0;
    while i < edits.len() {
        if matches!(edits[i], Edit::Equal { .. }) {
            i += 1;
            continue;
        }
        let start = i;
        while i < edits.len() && !matches!(edits[i], Edit::Equal { .. }) {
            i += 1;
        }
        edits[start..i].sort_by_key(|e| match *e {
            Edit::Delete { a } => (0, a),
            Edit::Insert { b } => (1, b),
            Edit::Equal { .. } => (2, 0),
        });
    }
}

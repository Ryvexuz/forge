//! Real-time playback pacing and nearest-rank percentile budget evaluator.
//!
//! Scheduling & accounting rules (exact integer nanoseconds):
//! - Frames are decoded back-to-back without skipping (`ready_ns[i] = sum_{k=0..=i} decode_ns[k]`).
//! - Presentation due time for frame `i` (0-indexed) at `fps` with `buffer_frames` start-up lead:
//!   `due_ns[i] = (buffer_frames + i) * 1_000_000_000 / fps` (integer division truncated down).
//! - Frame `i` is **dropped** if and only if `ready_ns[i] > due_ns[i]` (equality counts as on time).
//! - Nearest-rank `p99`: `ceil(0.99 * n)`-th smallest frame decode time (1-based).

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayBudgetReport {
    pub frames: usize,
    pub dropped: usize,
    pub p50_ns: u64,
    pub p99_ns: u64,
    pub max_ns: u64,
    pub total_decode_ns: u64,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayError {
    InvalidParameter(&'static str),
}

impl fmt::Display for PlayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidParameter(msg) => write!(f, "play evaluation error: {msg}"),
        }
    }
}

impl std::error::Error for PlayError {}

/// Computes exact nearest-rank percentile in `[1..=sorted.len()]`.
#[must_use]
pub fn nearest_rank_ns(sorted: &[u64], pct_num: u64, pct_den: u64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let n = sorted.len() as u64;
    let rank_1based = (n * pct_num).div_ceil(pct_den).max(1) as usize;
    sorted[rank_1based - 1]
}

/// Evaluates frame pacing and percentile budgets over measured per-frame decode+convert durations.
pub fn evaluate_playback(
    decode_times_ns: &[u64],
    fps: u64,
    buffer_frames: u64,
    p99_max_ns: u64,
) -> Result<PlayBudgetReport, PlayError> {
    if decode_times_ns.is_empty() || fps == 0 {
        return Err(PlayError::InvalidParameter("frames and fps must be > 0"));
    }
    let mut ready_ns: u128 = 0;
    let mut dropped = 0_usize;
    let mut max_ns = 0_u64;

    for (i, &dur) in decode_times_ns.iter().enumerate() {
        ready_ns = ready_ns
            .checked_add(u128::from(dur))
            .ok_or(PlayError::InvalidParameter("cumulative decode time overflow"))?;
        let due_ns = (u128::from(buffer_frames) + (i as u128))
            .checked_mul(1_000_000_000_u128)
            .ok_or(PlayError::InvalidParameter("due_ns overflow"))?
            / u128::from(fps);
        if ready_ns > due_ns {
            dropped += 1;
        }
        if dur > max_ns {
            max_ns = dur;
        }
    }

    let mut sorted = decode_times_ns.to_vec();
    sorted.sort_unstable();
    let p50_ns = nearest_rank_ns(&sorted, 50, 100);
    let p99_ns = nearest_rank_ns(&sorted, 99, 100);
    let passed = dropped == 0 && p99_ns <= p99_max_ns;

    Ok(PlayBudgetReport {
        frames: decode_times_ns.len(),
        dropped,
        p50_ns,
        p99_ns,
        max_ns,
        total_decode_ns: ready_ns as u64,
        passed,
    })
}

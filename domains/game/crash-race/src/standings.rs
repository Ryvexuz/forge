//! Live race standings, gap calculations, and position-change tracking.
//!
//! Pure deterministic ordering with zero physics dependencies and no unsafe code.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Current race status for an entrant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Actively racing on track.
    Racing,
    /// Crossed the finish line with an official total race time in milliseconds.
    Finished { total_ms: u64 },
    /// Did not finish; retired at the given race clock time in milliseconds.
    Dnf { at_ms: u64 },
    /// Disqualified from the race classification.
    Dsq,
}

/// Live snapshot of a single race entrant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Entrant {
    /// Unique entrant identifier.
    pub id: u32,
    /// Completed full laps.
    pub laps_done: u32,
    /// Normalized progress within the current lap, in `[0.0, 1.0)`.
    pub lap_progress: f64,
    /// Elapsed race time in milliseconds.
    pub elapsed_ms: u64,
    /// Classification status.
    pub status: Status,
}

/// Computed standing row for one entrant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
    /// 1-based classification position (`1..=n`).
    pub position: u32,
    /// Entrant identifier.
    pub id: u32,
    /// Gap to the race leader in milliseconds when defined.
    ///
    /// `Some(0)` for a finished or racing leader; `None` when lapped, DNF/DSQ,
    /// or comparing a racing car to a finished leader.
    pub gap_to_leader_ms: Option<i64>,
    /// Gap to the car immediately ahead in milliseconds when defined.
    pub gap_ahead_ms: Option<i64>,
    /// Whole laps behind the leader (`0` when on the lead lap or DNF/DSQ).
    pub laps_behind: u32,
}

/// Validation errors returned by [`compute`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StandingsError {
    /// Two or more entrants share the same `id`.
    DuplicateId,
    /// An entrant's `lap_progress` is outside the half-open interval `[0.0, 1.0)`.
    BadProgress,
    /// An entrant's `lap_progress` is `NaN` or infinite.
    NonFinite,
}

impl fmt::Display for StandingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StandingsError::DuplicateId => write!(f, "standings: duplicate entrant id"),
            StandingsError::BadProgress => {
                write!(f, "standings: lap_progress must be in [0.0, 1.0)")
            }
            StandingsError::NonFinite => write!(f, "standings: lap_progress is not finite"),
        }
    }
}

impl std::error::Error for StandingsError {}

/// Canonicalize `-0.0` to `+0.0` after validation so comparisons treat them identically.
#[inline]
fn normalize_progress(p: f64) -> f64 {
    if p == 0.0 { 0.0 } else { p }
}

/// Rank tier used to separate status classes before within-class ordering.
#[inline]
fn status_tier(status: Status) -> u8 {
    match status {
        Status::Finished { .. } => 0,
        Status::Racing => 1,
        Status::Dnf { .. } => 2,
        Status::Dsq => 3,
    }
}

/// Strict total ordering on validated entrants (independent of input order).
///
/// - `Finished` by `total_ms` ascending, then `id` ascending.
/// - `Racing` by `(laps_done, lap_progress)` descending (equivalent to
///   `laps_done + lap_progress` without precision loss on large lap counts),
///   then `elapsed_ms` ascending, then `id` ascending.
/// - `Dnf` by `at_ms` descending (later retirement ranks higher), then `id` ascending.
/// - `Dsq` by `id` ascending.
fn cmp_entrants(a: &Entrant, b: &Entrant) -> Ordering {
    match status_tier(a.status).cmp(&status_tier(b.status)) {
        Ordering::Equal => {}
        ord => return ord,
    }

    match (a.status, b.status) {
        (Status::Finished { total_ms: ta }, Status::Finished { total_ms: tb }) => {
            ta.cmp(&tb).then_with(|| a.id.cmp(&b.id))
        }
        (Status::Racing, Status::Racing) => {
            let pa = normalize_progress(a.lap_progress);
            let pb = normalize_progress(b.lap_progress);
            b.laps_done
                .cmp(&a.laps_done)
                .then_with(|| pb.partial_cmp(&pa).unwrap_or(Ordering::Equal))
                .then_with(|| a.elapsed_ms.cmp(&b.elapsed_ms))
                .then_with(|| a.id.cmp(&b.id))
        }
        (Status::Dnf { at_ms: da }, Status::Dnf { at_ms: db }) => {
            db.cmp(&da).then_with(|| a.id.cmp(&b.id))
        }
        (Status::Dsq, Status::Dsq) => a.id.cmp(&b.id),
        _ => unreachable!("status tiers already matched"),
    }
}

/// Compute exact whole laps behind and fractional lap gap when `ahead` is at or
/// ahead of `behind` in `(laps_done, lap_progress)`.
///
/// Uses integer arithmetic for the lap count so `laps_behind` never disagrees
/// with `gap_ms.is_none()` due to floating-point rounding near lap boundaries.
fn lap_delta(ahead: &Entrant, behind: &Entrant) -> (u32, Option<f64>) {
    let ahead_p = normalize_progress(ahead.lap_progress);
    let behind_p = normalize_progress(behind.lap_progress);

    if ahead.laps_done < behind.laps_done {
        return (0, Some(0.0));
    }

    let whole_laps = ahead.laps_done - behind.laps_done;
    if ahead_p >= behind_p {
        if whole_laps >= 1 {
            (whole_laps, None)
        } else {
            (0, Some(ahead_p - behind_p))
        }
    } else if whole_laps >= 2 {
        (whole_laps - 1, None)
    } else if whole_laps == 1 {
        let frac = 1.0 + (ahead_p - behind_p);
        (0, Some(frac.max(0.0)))
    } else {
        // Equal laps and ahead_p < behind_p cannot occur for ordered Racing entrants,
        // but fail closed to zero if called with a Finished entrant ahead of Racing.
        (0, Some(0.0))
    }
}

/// Convert a non-negative fractional lap difference into rounded milliseconds.
fn scaled_gap_ms(frac_laps: f64, lap_ref_ms: u64) -> Option<i64> {
    let raw = (frac_laps * lap_ref_ms as f64).round();
    // 2^63 is exact in IEEE 754 f64 and equals i64::MAX + 1.
    const I64_MAX_PLUS_ONE: f64 = 9_223_372_036_854_775_808.0;
    if !raw.is_finite() || !(0.0..I64_MAX_PLUS_ONE).contains(&raw) {
        return None;
    }
    Some(raw as i64)
}

/// Convert a finished-time difference `later_ms - earlier_ms` into `i64` without overflow.
fn finished_gap_ms(later_ms: u64, earlier_ms: u64) -> Option<i64> {
    let diff = later_ms.checked_sub(earlier_ms)?;
    i64::try_from(diff).ok()
}

/// Compute ordered race standings and gaps from a snapshot of entrants.
///
/// Validation fails closed with [`StandingsError`] if any entrant has a duplicate `id`,
/// non-finite `lap_progress`, or `lap_progress` outside `[0.0, 1.0)`.
///
/// `total_laps` is accepted as race metadata (`0` is allowed and does not error).
pub fn compute(
    entrants: &[Entrant],
    total_laps: u32,
    lap_ref_ms: u64,
) -> Result<Vec<Standing>, StandingsError> {
    let _ = total_laps;
    if entrants.is_empty() {
        return Ok(Vec::new());
    }

    let mut seen_ids = BTreeSet::new();
    for e in entrants {
        if !e.lap_progress.is_finite() {
            return Err(StandingsError::NonFinite);
        }
        if !(0.0..1.0).contains(&e.lap_progress) {
            return Err(StandingsError::BadProgress);
        }
        if !seen_ids.insert(e.id) {
            return Err(StandingsError::DuplicateId);
        }
    }

    let mut ordered: Vec<&Entrant> = entrants.iter().collect();
    ordered.sort_by(|a, b| cmp_entrants(a, b));

    let leader = ordered[0];
    let mut standings = Vec::with_capacity(ordered.len());

    for (idx, &entrant) in ordered.iter().enumerate() {
        let position = (idx + 1) as u32;
        let (gap_to_leader_ms, gap_ahead_ms, laps_behind) = match entrant.status {
            Status::Finished { total_ms } => {
                if idx == 0 {
                    (Some(0), None, 0)
                } else {
                    let leader_gap = match leader.status {
                        Status::Finished { total_ms: l_ms } => finished_gap_ms(total_ms, l_ms),
                        _ => None,
                    };
                    let ahead_gap = match ordered[idx - 1].status {
                        Status::Finished { total_ms: a_ms } => finished_gap_ms(total_ms, a_ms),
                        _ => None,
                    };
                    (leader_gap, ahead_gap, 0)
                }
            }
            Status::Racing => {
                if idx == 0 {
                    (Some(0), None, 0)
                } else {
                    let (laps_behind, gap_to_leader_ms) = match leader.status {
                        Status::Racing => {
                            let (lb, frac) = lap_delta(leader, entrant);
                            (lb, frac.and_then(|f| scaled_gap_ms(f, lap_ref_ms)))
                        }
                        Status::Finished { .. } => {
                            let (lb, _) = lap_delta(leader, entrant);
                            (lb, None)
                        }
                        _ => (0, None),
                    };
                    let gap_ahead_ms = match ordered[idx - 1].status {
                        Status::Racing => {
                            let (_, frac) = lap_delta(ordered[idx - 1], entrant);
                            frac.and_then(|f| scaled_gap_ms(f, lap_ref_ms))
                        }
                        _ => None,
                    };
                    (gap_to_leader_ms, gap_ahead_ms, laps_behind)
                }
            }
            Status::Dnf { .. } | Status::Dsq => (None, None, 0),
        };

        standings.push(Standing {
            position,
            id: entrant.id,
            gap_to_leader_ms,
            gap_ahead_ms,
            laps_behind,
        });
    }

    Ok(standings)
}

/// Return entrants whose position changed between `prev` and `next`, sorted by `id`.
///
/// Positive `delta` means the entrant gained places (e.g. P3 -> P1 yields `+2`).
/// Entrants present in only one slice are ignored.
pub fn position_changes(prev: &[Standing], next: &[Standing]) -> Vec<(u32, i32)> {
    let mut prev_pos = BTreeMap::new();
    for s in prev {
        prev_pos.entry(s.id).or_insert(s.position);
    }

    let mut changes = BTreeMap::new();
    for s in next {
        if let Some(&old) = prev_pos.get(&s.id) {
            let delta = old as i64 - s.position as i64;
            if delta != 0 {
                let clamped = delta.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                changes.entry(s.id).or_insert(clamped);
            }
        }
    }

    changes.into_iter().collect()
}

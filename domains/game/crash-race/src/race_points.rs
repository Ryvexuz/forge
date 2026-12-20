//! Championship points allocation with ties, DNFs, fastest-lap bonus, and countback.
//!
//! Pure deterministic logic using `BTreeMap`/`BTreeSet` with zero physics dependencies,
//! zero `HashMap` usage, no panics on invalid input, and no unsafe code.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Points configuration for a race or championship.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PointsTable {
    /// Points awarded to 1-indexed positions (`per_position[0]` is P1).
    /// Must be non-empty and non-increasing.
    pub per_position: Vec<u32>,
    /// Bonus points awarded for the fastest lap when eligible.
    pub fastest_lap_bonus: u32,
    /// Lowest (worst) classified position eligible for the fastest-lap bonus (inclusive).
    /// Position `0` disables the bonus because classified positions start at `1`.
    pub fastest_lap_min_position: usize,
}

impl PointsTable {
    /// Construct a validated [`PointsTable`].
    ///
    /// Returns [`PointsError::EmptyTable`] if `per_position` is empty, or
    /// [`PointsError::NonMonotoneTable`] if any position awards more points than
    /// the position ahead of it.
    pub fn new(
        per_position: Vec<u32>,
        fastest_lap_bonus: u32,
        fastest_lap_min_position: usize,
    ) -> Result<Self, PointsError> {
        validate_per_position(&per_position)?;
        Ok(Self {
            per_position,
            fastest_lap_bonus,
            fastest_lap_min_position,
        })
    }

    /// Standard top-10 points table: `[25, 18, 15, 12, 10, 8, 6, 4, 2, 1]`
    /// with a `+1` fastest-lap bonus for classified finishes in the top 10.
    pub fn standard() -> Self {
        Self {
            per_position: vec![25, 18, 15, 12, 10, 8, 6, 4, 2, 1],
            fastest_lap_bonus: 1,
            fastest_lap_min_position: 10,
        }
    }

    fn validate(&self) -> Result<(), PointsError> {
        validate_per_position(&self.per_position)
    }
}

fn validate_per_position(per_position: &[u32]) -> Result<(), PointsError> {
    if per_position.is_empty() {
        return Err(PointsError::EmptyTable);
    }
    if per_position.windows(2).any(|w| w[1] > w[0]) {
        return Err(PointsError::NonMonotoneTable);
    }
    Ok(())
}

/// Finishing entry for a single driver in a race.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finish {
    /// Unique driver identifier.
    pub driver_id: u32,
    /// 1-based classified finishing position, or `None` for a DNF.
    pub position: Option<u32>,
    /// Whether this driver set the race's fastest lap.
    pub fastest_lap: bool,
}

/// Points awarded to a single driver for a race.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Award {
    /// Driver identifier.
    pub driver_id: u32,
    /// Total points awarded for the race (base + eligible fastest-lap bonus).
    pub points: u32,
}

/// Validation errors returned by [`PointsTable::new`], [`award`], and
/// [`Championship::add_race`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointsError {
    /// The points table contains no positions.
    EmptyTable,
    /// The same driver ID appeared more than once in the race finishes.
    DuplicateDriver(u32),
    /// Two or more classified drivers share the same finishing position.
    DuplicatePosition(u32),
    /// A classified finish specified position `0` (positions are 1-indexed).
    PositionZero,
    /// Classified positions are not contiguous `1..=k`; carries the first missing position.
    GapInPositions(u32),
    /// More than one driver was marked with `fastest_lap = true`.
    MultipleFastestLaps,
    /// The points table increases at some position (`per_position[i + 1] > per_position[i]`).
    NonMonotoneTable,
}

impl fmt::Display for PointsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PointsError::EmptyTable => write!(f, "race_points: points table is empty"),
            PointsError::DuplicateDriver(id) => {
                write!(f, "race_points: duplicate driver id {id}")
            }
            PointsError::DuplicatePosition(pos) => {
                write!(f, "race_points: duplicate finishing position {pos}")
            }
            PointsError::PositionZero => {
                write!(f, "race_points: finishing position must be >= 1")
            }
            PointsError::GapInPositions(missing) => {
                write!(
                    f,
                    "race_points: gap in finishing positions (missing {missing})"
                )
            }
            PointsError::MultipleFastestLaps => {
                write!(f, "race_points: multiple drivers marked with fastest lap")
            }
            PointsError::NonMonotoneTable => {
                write!(f, "race_points: points table must be non-increasing")
            }
        }
    }
}

impl std::error::Error for PointsError {}

/// Validate `table` and `finishes`, then compute each driver's race award sorted by `driver_id`.
///
/// - Classified positions must be exactly `1..=k` with no duplicates, zeros, or gaps.
/// - Positions beyond `table.per_position.len()` score `0`.
/// - DNFs (`position: None`) score `0`.
/// - The fastest-lap bonus is awarded only when the holder is classified (not DNF) and
///   `position <= table.fastest_lap_min_position`.
/// - Addition saturates on `u32` overflow.
pub fn award(table: &PointsTable, finishes: &[Finish]) -> Result<Vec<Award>, PointsError> {
    table.validate()?;

    let mut seen_drivers = BTreeSet::new();
    let mut seen_positions = BTreeSet::new();
    let mut saw_fastest_lap = false;

    for finish in finishes {
        if !seen_drivers.insert(finish.driver_id) {
            return Err(PointsError::DuplicateDriver(finish.driver_id));
        }
        if let Some(pos) = finish.position {
            if pos == 0 {
                return Err(PointsError::PositionZero);
            }
            if !seen_positions.insert(pos) {
                return Err(PointsError::DuplicatePosition(pos));
            }
        }
        if finish.fastest_lap {
            if saw_fastest_lap {
                return Err(PointsError::MultipleFastestLaps);
            }
            saw_fastest_lap = true;
        }
    }

    let mut expected: u32 = 1;
    for &pos in &seen_positions {
        if pos != expected {
            return Err(PointsError::GapInPositions(expected));
        }
        expected = expected.saturating_add(1);
    }

    let mut awards = Vec::with_capacity(finishes.len());
    for finish in finishes {
        let points = match finish.position {
            Some(pos) => {
                let base = usize::try_from(pos - 1)
                    .ok()
                    .and_then(|idx| table.per_position.get(idx).copied())
                    .unwrap_or(0);
                let bonus = if finish.fastest_lap
                    && usize::try_from(pos).is_ok_and(|p| p <= table.fastest_lap_min_position)
                {
                    table.fastest_lap_bonus
                } else {
                    0
                };
                base.saturating_add(bonus)
            }
            None => 0,
        };
        awards.push(Award {
            driver_id: finish.driver_id,
            points,
        });
    }

    awards.sort_by_key(|a| a.driver_id);
    Ok(awards)
}

/// Multi-race championship accumulator with deterministic countback standings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Championship {
    /// Cumulative points per driver ID (saturating addition).
    pub totals: BTreeMap<u32, u32>,
    /// Recorded finishing positions per driver ID (`None` = DNF).
    pub results: BTreeMap<u32, Vec<Option<u32>>>,
}

impl Championship {
    /// Create an empty championship.
    pub fn new() -> Self {
        Self::default()
    }

    /// Validate and apply a race result atomically.
    ///
    /// On `Err`, the championship state is completely unchanged.
    pub fn add_race(
        &mut self,
        table: &PointsTable,
        finishes: &[Finish],
    ) -> Result<(), PointsError> {
        let awards = award(table, finishes)?;

        for item in awards {
            let total = self.totals.entry(item.driver_id).or_insert(0);
            *total = total.saturating_add(item.points);
        }
        for finish in finishes {
            self.results
                .entry(finish.driver_id)
                .or_default()
                .push(finish.position);
        }
        Ok(())
    }

    /// Compute championship standings as `(driver_id, total_points)`.
    ///
    /// Ordering:
    /// 1. Higher total points first.
    /// 2. Countback: most 1st-place finishes, then most 2nds, etc. (DNFs excluded).
    /// 3. Lowest `driver_id` first.
    pub fn standings(&self) -> Vec<(u32, u32)> {
        struct StandingEntry {
            driver_id: u32,
            total: u32,
            counts: Vec<(u32, usize)>,
        }

        let mut entries: Vec<StandingEntry> = self
            .totals
            .iter()
            .map(|(&driver_id, &total)| {
                let mut counts = BTreeMap::new();
                if let Some(positions) = self.results.get(&driver_id) {
                    for pos in positions.iter().copied().flatten() {
                        if pos >= 1 {
                            *counts.entry(pos).or_insert(0usize) += 1;
                        }
                    }
                }
                StandingEntry {
                    driver_id,
                    total,
                    counts: counts.into_iter().collect(),
                }
            })
            .collect();

        entries.sort_by(|a, b| {
            b.total
                .cmp(&a.total)
                .then_with(|| compare_countback_desc(&a.counts, &b.counts))
                .then_with(|| a.driver_id.cmp(&b.driver_id))
        });

        entries
            .into_iter()
            .map(|entry| (entry.driver_id, entry.total))
            .collect()
    }
}

/// Compare two sorted `(position, count)` slices for championship countback.
/// Returns `Ordering::Less` if `a` should rank ahead of `b`.
fn compare_countback_desc(a: &[(u32, usize)], b: &[(u32, usize)]) -> Ordering {
    let mut ia = a.iter().copied();
    let mut ib = b.iter().copied();
    let mut next_a = ia.next();
    let mut next_b = ib.next();

    loop {
        match (next_a, next_b) {
            (Some((pos_a, cnt_a)), Some((pos_b, cnt_b))) => match pos_a.cmp(&pos_b) {
                Ordering::Equal => {
                    if cnt_a != cnt_b {
                        return cnt_b.cmp(&cnt_a);
                    }
                    next_a = ia.next();
                    next_b = ib.next();
                }
                Ordering::Less => return Ordering::Less,
                Ordering::Greater => return Ordering::Greater,
            },
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            (None, None) => return Ordering::Equal,
        }
    }
}

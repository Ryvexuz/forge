//! Qualifying-based starting grid ordering, staggered slot positions, and reverse-grid helpers.
//!
//! Pure deterministic logic with zero physics dependencies, no `HashMap` usage, and no unsafe code.

use std::cmp::Ordering;
use std::fmt;

/// Qualifying result for a single car.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QualiEntry {
    /// Unique car identifier.
    pub car_id: u32,
    /// Best lap time in milliseconds, or `None` if no valid lap time was set.
    pub best_lap_ms: Option<u32>,
    /// Session timestamp in milliseconds when `best_lap_ms` was set.
    pub set_at_ms: u64,
}

/// Assigned starting grid slot for a single car.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridSlot {
    /// 1-based starting grid position (`1..=n`).
    pub position: u32,
    /// Car assigned to this slot.
    pub car_id: u32,
    /// 0-based grid row index (`i / columns`).
    pub row: u32,
    /// 0-based grid column index (`i % columns`).
    pub column: u32,
    /// Slot offset in metres as `[lateral, longitudinal]` behind the pole line.
    pub offset: [f32; 2],
}

/// Geometric layout parameters for a starting grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridLayout {
    /// Number of columns per row (must be `>= 1`).
    pub columns: u32,
    /// Longitudinal spacing between consecutive rows in metres (must be finite and `>= 0.0`).
    pub row_spacing_m: f32,
    /// Lateral spacing between adjacent columns in metres (must be finite and `>= 0.0`).
    pub column_spacing_m: f32,
    /// Additional longitudinal stagger per column index in metres (must be finite and `>= 0.0`).
    pub stagger_m: f32,
}

impl Default for GridLayout {
    fn default() -> Self {
        Self {
            columns: 2,
            row_spacing_m: 8.0,
            column_spacing_m: 4.0,
            stagger_m: 4.0,
        }
    }
}

/// Validation errors returned by starting grid functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridError {
    /// No qualifying entries were supplied.
    Empty,
    /// Two or more qualifying entries share the same `car_id`.
    DuplicateCar(u32),
    /// `GridLayout::columns` was zero.
    ZeroColumns,
    /// A layout spacing value or computed slot offset is `NaN` or infinite.
    NonFiniteLayout,
    /// One or more layout spacing values were negative.
    NegativeSpacing,
    /// Requested reverse-grid count `n` exceeded slice length `len`.
    ReverseCountTooLarge { n: usize, len: usize },
}

impl fmt::Display for GridError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GridError::Empty => write!(f, "start_grid: qualifying entries are empty"),
            GridError::DuplicateCar(id) => {
                write!(f, "start_grid: duplicate car_id {id}")
            }
            GridError::ZeroColumns => write!(f, "start_grid: grid columns must be at least 1"),
            GridError::NonFiniteLayout => {
                write!(f, "start_grid: layout spacing or offset is not finite")
            }
            GridError::NegativeSpacing => {
                write!(f, "start_grid: layout spacing values must be non-negative")
            }
            GridError::ReverseCountTooLarge { n, len } => {
                write!(f, "start_grid: reverse count {n} exceeds grid length {len}")
            }
        }
    }
}

impl std::error::Error for GridError {}

/// Canonicalize `-0.0` to `+0.0` so emitted offsets are deterministic.
#[inline]
fn normalize_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Strict total ordering over qualifying entries with distinct `car_id`s.
///
/// - Entries with a lap time precede entries without a lap time.
/// - Timed entries sort by `best_lap_ms` ascending, then `set_at_ms` ascending,
///   then `car_id` ascending.
/// - Untimed entries sort by `car_id` ascending.
fn cmp_quali(a: &QualiEntry, b: &QualiEntry) -> Ordering {
    match (a.best_lap_ms, b.best_lap_ms) {
        (Some(ta), Some(tb)) => ta
            .cmp(&tb)
            .then_with(|| a.set_at_ms.cmp(&b.set_at_ms))
            .then_with(|| a.car_id.cmp(&b.car_id)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.car_id.cmp(&b.car_id),
    }
}

/// Validate a [`GridLayout`] for non-zero columns and finite, non-negative spacings.
fn validate_layout(layout: &GridLayout) -> Result<(), GridError> {
    if layout.columns == 0 {
        return Err(GridError::ZeroColumns);
    }
    if !layout.row_spacing_m.is_finite()
        || !layout.column_spacing_m.is_finite()
        || !layout.stagger_m.is_finite()
    {
        return Err(GridError::NonFiniteLayout);
    }
    if layout.row_spacing_m < 0.0 || layout.column_spacing_m < 0.0 || layout.stagger_m < 0.0 {
        return Err(GridError::NegativeSpacing);
    }
    Ok(())
}

/// Compute the starting grid order of car IDs from qualifying entries.
///
/// Cars with lap times are sorted by `best_lap_ms` ascending. Ties are broken
/// by earlier `set_at_ms`, then lower `car_id`. Cars without a lap time (`None`)
/// are placed last, ordered by `car_id` ascending.
///
/// Returns [`GridError::Empty`] if `entries` is empty, or
/// [`GridError::DuplicateCar`] if any `car_id` appears more than once (when
/// multiple IDs are duplicated, the lowest duplicated `car_id` is reported for
/// full input-order determinism).
pub fn grid_order(entries: &[QualiEntry]) -> Result<Vec<u32>, GridError> {
    if entries.is_empty() {
        return Err(GridError::Empty);
    }

    let mut sorted: Vec<&QualiEntry> = entries.iter().collect();
    sorted.sort_unstable_by_key(|e| e.car_id);
    for pair in sorted.windows(2) {
        if pair[0].car_id == pair[1].car_id {
            return Err(GridError::DuplicateCar(pair[0].car_id));
        }
    }

    sorted.sort_unstable_by(|a, b| cmp_quali(a, b));
    Ok(sorted.into_iter().map(|e| e.car_id).collect())
}

/// Build the full starting grid with 1-based positions, row/column indices, and
/// staggered `[lateral, longitudinal]` offsets in metres behind the pole line.
///
/// For 0-based slot index `i`:
/// - `row = i / columns`
/// - `column = i % columns`
/// - `lateral = (column - (columns - 1) / 2.0) * column_spacing_m`
/// - `longitudinal = row * row_spacing_m + column * stagger_m`
pub fn build_grid(entries: &[QualiEntry], layout: &GridLayout) -> Result<Vec<GridSlot>, GridError> {
    validate_layout(layout)?;
    let order = grid_order(entries)?;

    let cols = layout.columns as usize;
    let center = f64::from(layout.columns - 1) * 0.5;
    let row_spacing = f64::from(normalize_zero(layout.row_spacing_m));
    let col_spacing = f64::from(normalize_zero(layout.column_spacing_m));
    let stagger = f64::from(normalize_zero(layout.stagger_m));

    let mut slots = Vec::with_capacity(order.len());
    for (i, car_id) in order.into_iter().enumerate() {
        let row = i / cols;
        let column = i % cols;
        let lateral = ((column as f64) - center) * col_spacing;
        let longitudinal = (row as f64) * row_spacing + (column as f64) * stagger;

        let lat_f32 = normalize_zero(lateral as f32);
        let lon_f32 = normalize_zero(longitudinal as f32);
        if !lat_f32.is_finite() || !lon_f32.is_finite() {
            return Err(GridError::NonFiniteLayout);
        }

        slots.push(GridSlot {
            position: (i + 1) as u32,
            car_id,
            row: row as u32,
            column: column as u32,
            offset: [lat_f32, lon_f32],
        });
    }

    Ok(slots)
}

/// Reverse the first `n` cars of `order` for reverse-grid races.
///
/// Returns [`GridError::ReverseCountTooLarge`] if `n > order.len()`.
pub fn reverse_top(order: &[u32], n: usize) -> Result<Vec<u32>, GridError> {
    if n > order.len() {
        return Err(GridError::ReverseCountTooLarge {
            n,
            len: order.len(),
        });
    }

    let mut reversed = order.to_vec();
    reversed[..n].reverse();
    Ok(reversed)
}

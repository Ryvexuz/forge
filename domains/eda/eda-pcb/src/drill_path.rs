use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Maximum permitted absolute coordinate in nanometres (1 km).
///
/// Keeping coordinates within `[-MAX_COORD_NM, MAX_COORD_NM]` guarantees that
/// squared Euclidean deltas `dx² + dy² <= 8 × 10²⁴` never overflow `u128`.
pub const MAX_COORD_NM: i64 = 1_000_000_000_000;

const MAX_COORD_NM_U64: u64 = MAX_COORD_NM as u64;

/// A single drill hole positioned in integer nanometres.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hole {
    pub id: u32,
    pub x_nm: i64,
    pub y_nm: i64,
    pub tool: u32,
}

/// Output of drill path planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrillPlan {
    /// Distinct tool identifiers in ascending execution order.
    pub tool_order: Vec<u32>,
    /// Ordered hole identifiers across all tools.
    pub sequence: Vec<u32>,
    /// Total head travel in nanometres using integer Euclidean segments.
    pub travel_nm: u128,
}

/// Validation errors returned by [`plan`] and [`plan_naive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrillPathError {
    /// The input slice contained no holes.
    Empty,
    /// Two or more holes shared the same `id`.
    DuplicateId { id: u32 },
    /// A coordinate (hole or start position) exceeded `[-MAX_COORD_NM, MAX_COORD_NM]`.
    OutOfRange { value_nm: i64 },
    /// Two holes using the same tool had identical `(x_nm, y_nm)` coordinates.
    DuplicateHit { tool: u32, x_nm: i64, y_nm: i64 },
}

impl fmt::Display for DrillPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "drill path input contains no holes"),
            Self::DuplicateId { id } => write!(f, "duplicate hole id: {id}"),
            Self::OutOfRange { value_nm } => write!(
                f,
                "coordinate {value_nm} nm exceeds allowed range [-{MAX_COORD_NM}, {MAX_COORD_NM}]"
            ),
            Self::DuplicateHit { tool, x_nm, y_nm } => {
                write!(f, "duplicate drill hit for tool {tool} at ({x_nm}, {y_nm})")
            }
        }
    }
}

impl std::error::Error for DrillPathError {}

/// Exact integer floor square root on `u128` using Newton's method.
pub fn isqrt(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let bits = 128 - n.leading_zeros();
    let mut x = 1u128 << bits.div_ceil(2);
    loop {
        let q = n / x;
        // Overflow-safe floor((x + q) / 2).
        let next = (x & q) + ((x ^ q) >> 1);
        if next >= x {
            return x;
        }
        x = next;
    }
}

fn dist_sq_u128(a: (i64, i64), b: (i64, i64)) -> Option<u128> {
    let dx = (i128::from(b.0) - i128::from(a.0)).unsigned_abs();
    let dy = (i128::from(b.1) - i128::from(a.1)).unsigned_abs();
    let dx2 = dx.checked_mul(dx)?;
    let dy2 = dy.checked_mul(dy)?;
    dx2.checked_add(dy2)
}

fn distance_nm(a: (i64, i64), b: (i64, i64)) -> u128 {
    if let Some(d2) = dist_sq_u128(a, b) {
        return isqrt(d2);
    }

    // Exact overflow-safe fallback for coordinates outside MAX_COORD_NM.
    let dx = (i128::from(b.0) - i128::from(a.0)).unsigned_abs();
    let dy = (i128::from(b.1) - i128::from(a.1)).unsigned_abs();
    let dx2 = dx * dx;
    let dy2 = dy * dy;
    let (sum_lo, carry) = dx2.overflowing_add(dy2);
    if !carry {
        return isqrt(sum_lo);
    }

    // sum = 2^128 + sum_lo, with floor(sqrt(sum)) in [2^64, 2^65 - 1].
    let mut lo = 1u128 << 64;
    let mut hi = (1u128 << 65) - 1;
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        let k = mid - (1u128 << 64);
        let le_sum = match k
            .checked_mul(1u128 << 65)
            .and_then(|t| t.checked_add(k * k))
        {
            Some(rhs) => rhs <= sum_lo,
            None => false,
        };
        if le_sum {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// Computes total head travel in nanometres starting at `start` and visiting
/// `holes` in the exact order given.
///
/// Each segment uses integer Euclidean distance `isqrt(dx² + dy²)`.
pub fn travel_length(start: (i64, i64), holes: &[Hole]) -> u128 {
    let mut head = start;
    let mut total = 0u128;
    for hole in holes {
        let next = (hole.x_nm, hole.y_nm);
        total = total.saturating_add(distance_nm(head, next));
        head = next;
    }
    total
}

fn check_coord(value_nm: i64) -> Result<(), DrillPathError> {
    if value_nm.unsigned_abs() > MAX_COORD_NM_U64 {
        return Err(DrillPathError::OutOfRange { value_nm });
    }
    Ok(())
}

fn validate_and_group(
    holes: &[Hole],
    start: (i64, i64),
) -> Result<BTreeMap<u32, Vec<Hole>>, DrillPathError> {
    if holes.is_empty() {
        return Err(DrillPathError::Empty);
    }
    check_coord(start.0)?;
    check_coord(start.1)?;

    let mut seen_ids = BTreeSet::new();
    let mut seen_hits = BTreeSet::new();
    let mut groups: BTreeMap<u32, Vec<Hole>> = BTreeMap::new();

    for &hole in holes {
        check_coord(hole.x_nm)?;
        check_coord(hole.y_nm)?;
        if !seen_ids.insert(hole.id) {
            return Err(DrillPathError::DuplicateId { id: hole.id });
        }
        if !seen_hits.insert((hole.tool, hole.x_nm, hole.y_nm)) {
            return Err(DrillPathError::DuplicateHit {
                tool: hole.tool,
                x_nm: hole.x_nm,
                y_nm: hole.y_nm,
            });
        }
        groups.entry(hole.tool).or_default().push(hole);
    }

    Ok(groups)
}

fn nearest_neighbor_tour(entry: (i64, i64), group: &[Hole]) -> Vec<Hole> {
    let mut used = vec![false; group.len()];
    let mut tour = Vec::with_capacity(group.len());
    let mut head = entry;

    for _ in 0..group.len() {
        let mut best_idx = 0usize;
        let mut best_key: Option<(u128, u32)> = None;
        for (idx, hole) in group.iter().enumerate() {
            if used[idx] {
                continue;
            }
            let d2 = dist_sq_u128(head, (hole.x_nm, hole.y_nm))
                .expect("validated coordinates fit in u128");
            let key = (d2, hole.id);
            if best_key.is_none_or(|cur| key < cur) {
                best_key = Some(key);
                best_idx = idx;
            }
        }
        used[best_idx] = true;
        let chosen = group[best_idx];
        tour.push(chosen);
        head = (chosen.x_nm, chosen.y_nm);
    }

    tour
}

fn two_opt_pass(entry: (i64, i64), tour: &mut [Hole]) -> bool {
    let n = tour.len();
    if n < 2 {
        return false;
    }
    for i in 0..n - 1 {
        let prev = if i == 0 {
            entry
        } else {
            (tour[i - 1].x_nm, tour[i - 1].y_nm)
        };
        let a = (tour[i].x_nm, tour[i].y_nm);
        for j in (i + 1)..n {
            let b = (tour[j].x_nm, tour[j].y_nm);
            let old_cost = if j + 1 < n {
                let next = (tour[j + 1].x_nm, tour[j + 1].y_nm);
                distance_nm(prev, a).saturating_add(distance_nm(b, next))
            } else {
                distance_nm(prev, a)
            };
            let new_cost = if j + 1 < n {
                let next = (tour[j + 1].x_nm, tour[j + 1].y_nm);
                distance_nm(prev, b).saturating_add(distance_nm(a, next))
            } else {
                distance_nm(prev, b)
            };
            if new_cost < old_cost {
                tour[i..=j].reverse();
                return true;
            }
        }
    }
    false
}

/// Plans a deterministic drill tour grouped by ascending tool number.
///
/// Within each tool group, a nearest-neighbour tour is built from the current
/// head position (ties broken by lowest `id`), followed by up to
/// `two_opt_passes` first-improvement 2-opt passes (`i` and `j` ascending),
/// stopping early when a pass produces no improvement. The head position
/// carries over between tools.
pub fn plan(
    holes: &[Hole],
    start: (i64, i64),
    two_opt_passes: u32,
) -> Result<DrillPlan, DrillPathError> {
    let groups = validate_and_group(holes, start)?;

    let mut tool_order = Vec::with_capacity(groups.len());
    let mut sequence = Vec::with_capacity(holes.len());
    let mut travel_nm = 0u128;
    let mut head = start;

    for (tool, group) in groups {
        tool_order.push(tool);
        let mut tour = nearest_neighbor_tour(head, &group);
        for _ in 0..two_opt_passes {
            if !two_opt_pass(head, &mut tour) {
                break;
            }
        }
        travel_nm = travel_nm.saturating_add(travel_length(head, &tour));
        if let Some(last) = tour.last() {
            head = (last.x_nm, last.y_nm);
        }
        for hole in tour {
            sequence.push(hole.id);
        }
    }

    Ok(DrillPlan {
        tool_order,
        sequence,
        travel_nm,
    })
}

/// Baseline planner visiting holes in input order, grouped by ascending tool.
pub fn plan_naive(holes: &[Hole], start: (i64, i64)) -> Result<DrillPlan, DrillPathError> {
    let groups = validate_and_group(holes, start)?;

    let mut tool_order = Vec::with_capacity(groups.len());
    let mut sequence = Vec::with_capacity(holes.len());
    let mut travel_nm = 0u128;
    let mut head = start;

    for (tool, group) in groups {
        tool_order.push(tool);
        travel_nm = travel_nm.saturating_add(travel_length(head, &group));
        if let Some(last) = group.last() {
            head = (last.x_nm, last.y_nm);
        }
        for hole in group {
            sequence.push(hole.id);
        }
    }

    Ok(DrillPlan {
        tool_order,
        sequence,
        travel_nm,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_opt_removes_crossing_on_four_point_square() {
        let mut tour = [
            Hole {
                id: 1,
                x_nm: 0,
                y_nm: 0,
                tool: 1,
            },
            Hole {
                id: 2,
                x_nm: 10,
                y_nm: 10,
                tool: 1,
            },
            Hole {
                id: 3,
                x_nm: 0,
                y_nm: 10,
                tool: 1,
            },
            Hole {
                id: 4,
                x_nm: 10,
                y_nm: 0,
                tool: 1,
            },
        ];
        let before = travel_length((0, 0), &tour);
        assert!(two_opt_pass((0, 0), &mut tour));
        let after = travel_length((0, 0), &tour);
        assert!(after < before);
        assert_eq!(tour.map(|h| h.id), [1, 3, 2, 4]);
        assert!(!two_opt_pass((0, 0), &mut tour));
    }

    fn mul_u128_wide(a: u128, b: u128) -> (u128, u128) {
        let a_lo = a & u128::from(u64::MAX);
        let a_hi = a >> 64;
        let b_lo = b & u128::from(u64::MAX);
        let b_hi = b >> 64;
        let p0 = a_lo * b_lo;
        let p1 = a_lo * b_hi;
        let p2 = a_hi * b_lo;
        let p3 = a_hi * b_hi;
        let (lo1, c1) = p0.overflowing_add(p1 << 64);
        let (lo, c2) = lo1.overflowing_add(p2 << 64);
        let hi = p3 + (p1 >> 64) + (p2 >> 64) + u128::from(c1) + u128::from(c2);
        (hi, lo)
    }

    fn add_u256(a: (u128, u128), b: (u128, u128)) -> (u128, u128) {
        let (lo, carry) = a.1.overflowing_add(b.1);
        let hi =
            a.0.checked_add(b.0 + u128::from(carry))
                .expect("sum fits in u256");
        (hi, lo)
    }

    fn assert_exact_distance(a: (i64, i64), b: (i64, i64)) -> u128 {
        let d = distance_nm(a, b);
        let dx = (i128::from(b.0) - i128::from(a.0)).unsigned_abs();
        let dy = (i128::from(b.1) - i128::from(a.1)).unsigned_abs();
        let sum = add_u256(mul_u128_wide(dx, dx), mul_u128_wide(dy, dy));
        let d2 = mul_u128_wide(d, d);
        let d_next = d.checked_add(1).expect("d + 1 fits in u128");
        let d_next2 = mul_u128_wide(d_next, d_next);
        assert!(d2 <= sum, "d^2 > dx^2 + dy^2 for {a:?} -> {b:?}: d={d}");
        assert!(
            sum < d_next2,
            "(d+1)^2 <= dx^2 + dy^2 for {a:?} -> {b:?}: d={d}"
        );
        d
    }

    #[test]
    fn distance_nm_handles_extreme_i64_coords() {
        // |dx| = |dy| = 2^64 - 1, exact floor(sqrt(2 * (2^64 - 1)^2)).
        let d = assert_exact_distance((i64::MIN, i64::MIN), (i64::MAX, i64::MAX));
        assert_eq!(d, 26_087_635_650_665_564_423_u128);
        assert_eq!(
            assert_exact_distance((i64::MIN, i64::MAX), (i64::MAX, i64::MIN)),
            d
        );
        // Exact transition across carry = false (2^64 - 1) -> carry = true (2^64).
        assert_eq!(
            assert_exact_distance((i64::MIN, i64::MIN), (i64::MAX, i64::MIN + 6_074_000_999)),
            (1u128 << 64) - 1
        );
        assert_eq!(
            assert_exact_distance((i64::MIN, i64::MIN), (i64::MAX, i64::MIN + 6_074_001_000)),
            1u128 << 64
        );
        // Exact transition past (2^64 + 1)^2 = 2^128 + 2^65 + 1.
        assert_eq!(
            assert_exact_distance((i64::MIN, i64::MIN), (i64::MAX, i64::MIN + 8_589_934_592)),
            (1u128 << 64) + 1
        );
    }
}

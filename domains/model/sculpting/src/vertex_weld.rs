//! Epsilon vertex welding with stable index remapping and degenerate-triangle removal.
//!
//! Pure `std`, deterministic across Linux and Windows, zero `unsafe`, and fail-closed on
//! non-finite inputs, negative epsilon, out-of-range triangle indices, or vertex counts
//! exceeding `u32::MAX`.
//!
//! # Algorithm & Invariants
//!
//! - [`weld`] partitions vertices into clusters using a deterministic uniform grid keyed by
//!   `BTreeMap<(i64, i64, i64), Vec<u32>>` (checking all 27 neighbouring cells) when `eps > 0`,
//!   or exact canonicalized bit keys when `eps == 0` (treating `-0.0 == 0.0`).
//! - **Greedy representative clustering (no transitive chaining):** vertices are processed in
//!   ascending input index order. Each vertex joins the earliest (lowest original index)
//!   existing representative within Euclidean distance `<= eps`. If `dist(a, b) <= eps` and
//!   `dist(b, c) <= eps` while `dist(a, c) > eps`, then `b` joins `a` and `c` starts a new
//!   cluster rather than chaining through `b`.
//! - **Bit-exact representatives & stable ordering:** output positions are exact copies of
//!   their cluster representatives (no averaging), ordered by first representative appearance.
//! - **Degenerate-triangle removal:** after remapping triangle indices, any triangle with two
//!   or more equal welded vertex indices is dropped and counted in
//!   [`WeldResult::removed_triangles`]. Duplicate non-degenerate triangles (including opposite
//!   winding) are preserved.
//! - [`compact_unused`] removes vertices not referenced by any remaining triangle, updating
//!   both `indices` and `remap` while preserving relative vertex order.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;
use std::hash::{BuildHasherDefault, Hasher};

#[derive(Default)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ (b as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }
}

type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// 3D point in double precision.
pub type P3 = [f64; 3];

/// Lower bound on uniform-grid cell size to prevent division blow-up for subnormal epsilons.
const TINY_CELL: f64 = 1e-300;

/// Maximum absolute grid-cell index (`2^62`), exact in `f64` and safe from `i64` overflow
/// when adding or subtracting `1` during 27-neighbour queries.
const MAX_CELL_I64: i64 = 1_i64 << 62;
const MAX_CELL_F64: f64 = MAX_CELL_I64 as f64;

/// Odd 64-bit mixing multipliers for the deterministic L1/L2 occupancy pre-filter in front
/// of the `BTreeMap` uniform grid.
const HASH_KX: u64 = 0x9E37_79B9_7F4A_7C15;
const HASH_KY: u64 = 0xBF58_476D_1CE4_E5B9;
const HASH_KZ: u64 = 0x94D0_49BB_1331_11EB;

/// Thresholds within which `eps * eps` neither underflows nor overflows in `f64`.
const NORMAL_EPS_MIN: f64 = 1e-150;
const NORMAL_EPS_MAX: f64 = 1e150;

/// Result of welding vertices and remapping triangles via [`weld`] (or compacting via
/// [`compact_unused`]).
#[derive(Debug, Clone, PartialEq)]
pub struct WeldResult {
    /// Welded vertex positions, bit-exact copies of each cluster's lowest-index
    /// representative, ordered by first representative appearance.
    pub positions: Vec<P3>,
    /// Remapped non-degenerate triangles. Duplicate triangles are preserved.
    pub indices: Vec<[u32; 3]>,
    /// Mapping from each original vertex index `i` to its welded vertex index in `positions`
    /// (`remap.len() == input_positions.len()`). After [`compact_unused`], entries whose
    /// welded vertex was dropped are set to `u32::MAX`.
    pub remap: Vec<u32>,
    /// Number of input triangles removed because two or more of their welded vertex indices
    /// became equal.
    pub removed_triangles: usize,
}

/// Errors returned by [`weld`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeldError {
    /// `eps` or at least one vertex coordinate is `NaN` or infinite.
    NonFinite,
    /// `eps` is strictly negative (`eps < 0.0`).
    NegativeEpsilon,
    /// Triangle `tri` references a vertex index `>= positions.len()`.
    IndexOutOfRange {
        /// Zero-based index of the offending triangle in `tris`.
        tri: usize,
    },
    /// Input contains more than `u32::MAX` vertices.
    TooManyVertices,
}

impl fmt::Display for WeldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite epsilon or vertex coordinate"),
            Self::NegativeEpsilon => write!(f, "weld epsilon must be non-negative"),
            Self::IndexOutOfRange { tri } => {
                write!(f, "triangle {tri} references an out-of-range vertex index")
            }
            Self::TooManyVertices => write!(f, "vertex count exceeds u32::MAX"),
        }
    }
}

impl std::error::Error for WeldError {}

/// Canonical bit key for a finite `f64`, collapsing `-0.0` and `+0.0` to `0`.
#[inline]
fn canonical_bits(x: f64) -> u64 {
    if x == 0.0 { 0 } else { x.to_bits() }
}

/// Maps a finite coordinate to a uniform-grid cell index, clamped to
/// `[-MAX_CELL_I64, MAX_CELL_I64]` so neighbour offsets `±1` never overflow `i64`.
#[inline]
fn cell_coord(x: f64, cell_size: f64) -> i64 {
    let q = (x / cell_size).floor();
    if q >= MAX_CELL_F64 {
        MAX_CELL_I64
    } else if q <= -MAX_CELL_F64 {
        -MAX_CELL_I64
    } else {
        q as i64
    }
}

/// Selects a uniform-grid cell size `>= max(eps, TINY_CELL)` with sufficient rounding margin
/// so that any two finite coordinates within `eps` map to cell indices differing by at most `1`.
#[inline]
fn select_cell_size(eps: f64, max_abs: f64) -> f64 {
    if eps >= f64::MAX * 0.5 {
        f64::MAX
    } else if max_abs / 1e12 > eps {
        (2.0 * eps).max(TINY_CELL)
    } else {
        (eps * (1.0 + 1e-3)).max(TINY_CELL)
    }
}

/// Returns `true` iff the Euclidean distance between `a` and `b` is `<= eps`.
///
/// Handles both normal-range `eps` (fast squared-distance path) and extreme `eps` where
/// `eps * eps` would overflow or underflow.
#[inline]
fn within_eps(a: P3, b: P3, eps: f64, eps_sq: f64, normal_eps: bool) -> bool {
    if normal_eps {
        let dx = a[0] - b[0];
        if dx.abs() > eps {
            return false;
        }
        let dy = a[1] - b[1];
        if dy.abs() > eps {
            return false;
        }
        let dz = a[2] - b[2];
        if dz.abs() > eps {
            return false;
        }
        dx * dx + dy * dy + dz * dz <= eps_sq
    } else if eps > NORMAL_EPS_MAX {
        // Scale coordinates before subtracting to avoid `a[k] - b[k]` overflow at huge ranges.
        let ux = a[0] / eps - b[0] / eps;
        if ux.abs() > 1.0 {
            return false;
        }
        let uy = a[1] / eps - b[1] / eps;
        if uy.abs() > 1.0 {
            return false;
        }
        let uz = a[2] / eps - b[2] / eps;
        if uz.abs() > 1.0 {
            return false;
        }
        ux * ux + uy * uy + uz * uz <= 1.0
    } else {
        let dx = a[0] - b[0];
        if dx.abs() > eps {
            return false;
        }
        let dy = a[1] - b[1];
        if dy.abs() > eps {
            return false;
        }
        let dz = a[2] - b[2];
        if dz.abs() > eps {
            return false;
        }
        let ux = dx / eps;
        let uy = dy / eps;
        let uz = dz / eps;
        ux * ux + uy * uy + uz * uz <= 1.0
    }
}

/// Welds vertices within Euclidean distance `eps`, remaps triangle indices, and drops
/// triangles that become degenerate (any two equal welded vertex indices).
///
/// # Errors
///
/// - [`WeldError::TooManyVertices`] if `positions.len() > u32::MAX as usize`.
/// - [`WeldError::NonFinite`] if `eps` or any vertex coordinate is `NaN` or infinite.
/// - [`WeldError::NegativeEpsilon`] if `eps < 0.0`.
/// - [`WeldError::IndexOutOfRange`] if any triangle references an index `>= positions.len()`.
///
/// # Notes
///
/// - When `eps == 0.0`, only bit-identical positions merge (with `-0.0` treated equal to `0.0`),
///   and the retained position is a bit-exact copy of the lowest-index representative.
/// - Clustering is greedy and representative-based: a vertex joins the lowest-index earlier
///   representative within `eps`, so chaining (`dist(a, b) <= eps`, `dist(b, c) <= eps`,
///   `dist(a, c) > eps`) keeps `c` separate from `a`.
/// - Duplicate non-degenerate triangles are preserved.
pub fn weld(positions: &[P3], tris: &[[u32; 3]], eps: f64) -> Result<WeldResult, WeldError> {
    if u32::try_from(positions.len()).is_err() {
        return Err(WeldError::TooManyVertices);
    }
    if !eps.is_finite() {
        return Err(WeldError::NonFinite);
    }
    if eps < 0.0 {
        return Err(WeldError::NegativeEpsilon);
    }

    let n = positions.len();
    let mut max_abs = 0.0_f64;
    for p in positions {
        if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
            return Err(WeldError::NonFinite);
        }
        max_abs = max_abs.max(p[0].abs()).max(p[1].abs()).max(p[2].abs());
    }

    for (tri_idx, &[a, b, c]) in tris.iter().enumerate() {
        if (a as usize) >= n || (b as usize) >= n || (c as usize) >= n {
            return Err(WeldError::IndexOutOfRange { tri: tri_idx });
        }
    }

    if n == 0 {
        return Ok(WeldResult {
            positions: Vec::new(),
            indices: Vec::new(),
            remap: Vec::new(),
            removed_triangles: 0,
        });
    }

    let mut out_positions: Vec<P3> = Vec::with_capacity(n);
    let mut remap: Vec<u32> = Vec::with_capacity(n);

    if eps == 0.0 {
        let mut exact_map: FxHashMap<(u64, u64, u64), u32> =
            FxHashMap::with_capacity_and_hasher(n, Default::default());
        for &p in positions {
            let key = (
                canonical_bits(p[0]),
                canonical_bits(p[1]),
                canonical_bits(p[2]),
            );
            match exact_map.entry(key) {
                Entry::Occupied(entry) => {
                    remap.push(*entry.get());
                }
                Entry::Vacant(entry) => {
                    let id = out_positions.len() as u32;
                    out_positions.push(p);
                    entry.insert(id);
                    remap.push(id);
                }
            }
        }
    } else {
        let cell_size = select_cell_size(eps, max_abs);
        let normal_eps = (NORMAL_EPS_MIN..=NORMAL_EPS_MAX).contains(&eps);
        let eps_sq = if normal_eps { eps * eps } else { 0.0 };

        // Map each occupied cell to `(head_rep, tail_rep)` of a flat singly-linked list
        // stored in `next_rep` in strictly ascending `rep_id` order (zero per-cell `Vec` allocs).
        let mut grid: FxHashMap<(i64, i64, i64), (u32, u32)> =
            FxHashMap::with_capacity_and_hasher(n, Default::default());
        let mut next_rep: Vec<u32> = Vec::with_capacity(n);
        // Zero-false-negative occupancy bitset pre-filtering empty neighbour cells before
        // querying `grid` (purely an acceleration structure; `grid` remains authoritative).
        let num_bits = n
            .saturating_mul(16)
            .clamp(1024, 1 << 20)
            .next_power_of_two();
        let shift = 64 - num_bits.trailing_zeros();
        let mut occupied = vec![0_u64; num_bits >> 6];

        for &p in positions {
            let cx = cell_coord(p[0], cell_size);
            let cy = cell_coord(p[1], cell_size);
            let cz = cell_coord(p[2], cell_size);

            let xs = [cx - 1, cx, cx + 1];
            let ys = [cy - 1, cy, cy + 1];
            let zs = [cz - 1, cz, cz + 1];
            let hx = [
                (xs[0] as u64).wrapping_mul(HASH_KX),
                (xs[1] as u64).wrapping_mul(HASH_KX),
                (xs[2] as u64).wrapping_mul(HASH_KX),
            ];
            let hy = [
                (ys[0] as u64).wrapping_mul(HASH_KY),
                (ys[1] as u64).wrapping_mul(HASH_KY),
                (ys[2] as u64).wrapping_mul(HASH_KY),
            ];
            let hz = [
                (zs[0] as u64).wrapping_mul(HASH_KZ),
                (zs[1] as u64).wrapping_mul(HASH_KZ),
                (zs[2] as u64).wrapping_mul(HASH_KZ),
            ];

            let mut best = u32::MAX;
            'search: for ix in 0..3 {
                let nx = xs[ix];
                let h_x = hx[ix];
                for iy in 0..3 {
                    let ny = ys[iy];
                    let h_xy = h_x ^ hy[iy];
                    for iz in 0..3 {
                        let h = ((h_xy ^ hz[iz]) >> shift) as usize;
                        if (occupied[h >> 6] & (1_u64 << (h & 63))) == 0 {
                            continue;
                        }
                        if let Some(&(head, _)) = grid.get(&(nx, ny, zs[iz])) {
                            let mut rep_id = head;
                            while rep_id != u32::MAX {
                                if rep_id >= best {
                                    break;
                                }
                                if within_eps(
                                    p,
                                    out_positions[rep_id as usize],
                                    eps,
                                    eps_sq,
                                    normal_eps,
                                ) {
                                    best = rep_id;
                                    if best == 0 {
                                        break 'search;
                                    }
                                    break;
                                }
                                rep_id = next_rep[rep_id as usize];
                            }
                        }
                    }
                }
            }

            if best != u32::MAX {
                remap.push(best);
            } else {
                let id = out_positions.len() as u32;
                out_positions.push(p);
                next_rep.push(u32::MAX);
                let h = ((hx[1] ^ hy[1] ^ hz[1]) >> shift) as usize;
                occupied[h >> 6] |= 1_u64 << (h & 63);
                match grid.entry((cx, cy, cz)) {
                    Entry::Occupied(mut entry) => {
                        let tail = entry.get().1;
                        next_rep[tail as usize] = id;
                        entry.get_mut().1 = id;
                    }
                    Entry::Vacant(entry) => {
                        entry.insert((id, id));
                    }
                }
                remap.push(id);
            }
        }
    }

    let mut indices: Vec<[u32; 3]> = Vec::with_capacity(tris.len());
    let mut removed_triangles: usize = 0;

    for &[a, b, c] in tris {
        let wa = remap[a as usize];
        let wb = remap[b as usize];
        let wc = remap[c as usize];
        if wa == wb || wb == wc || wa == wc {
            removed_triangles += 1;
        } else {
            indices.push([wa, wb, wc]);
        }
    }

    Ok(WeldResult {
        positions: out_positions,
        indices,
        remap,
        removed_triangles,
    })
}

/// Drops vertices in `result` that are not referenced by any triangle in `result.indices`.
///
/// Surviving vertices preserve their original relative order and bit-exact positions.
/// Both `result.indices` and `result.remap` are updated to the compacted vertex indices;
/// entries in `result.remap` whose welded vertex was dropped are set to `u32::MAX`.
/// `result.removed_triangles` is preserved unchanged.
pub fn compact_unused(result: WeldResult) -> WeldResult {
    let n = result.positions.len();
    let mut used = vec![false; n];
    for tri in &result.indices {
        for &v in tri {
            if let Some(slot) = used.get_mut(v as usize) {
                *slot = true;
            }
        }
    }

    let mut old_to_new = vec![u32::MAX; n];
    let mut new_positions = Vec::with_capacity(n);
    for (old_idx, pos) in result.positions.into_iter().enumerate() {
        if used[old_idx] {
            old_to_new[old_idx] = new_positions.len() as u32;
            new_positions.push(pos);
        }
    }

    let new_indices = result
        .indices
        .into_iter()
        .map(|[a, b, c]| {
            [
                old_to_new.get(a as usize).copied().unwrap_or(u32::MAX),
                old_to_new.get(b as usize).copied().unwrap_or(u32::MAX),
                old_to_new.get(c as usize).copied().unwrap_or(u32::MAX),
            ]
        })
        .collect();

    let new_remap = result
        .remap
        .into_iter()
        .map(|old| old_to_new.get(old as usize).copied().unwrap_or(u32::MAX))
        .collect();

    WeldResult {
        positions: new_positions,
        indices: new_indices,
        remap: new_remap,
        removed_triangles: result.removed_triangles,
    }
}

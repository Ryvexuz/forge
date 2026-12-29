//! 3D uniform-grid spatial hashes and deterministic broadphase helpers (`SpatialHash`, `DSpatialHash`,
//! `FlatAabbSpatialHash`, `FlatPointSpatialHash`, `point_candidate_pairs`, `aabb_bipartite_pairs`).

use crate::aabb::{Aabb3, DAabb3};
use crate::vec::DVec3;
use core::fmt;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Cell(i32, i32, i32);

macro_rules! impl_spatial_hash {
    ($name:ident, $aabb:ident, $scalar:ty) => {
        pub struct $name<T> {
            cell_size: $scalar,
            inv_cell_size: $scalar,
            items: Vec<($aabb, T)>,
            cells: HashMap<Cell, Vec<usize>>,
            seen: Vec<u32>,
            stamp: u32,
        }

        impl<T> $name<T> {
            pub fn new(cell_size: $scalar) -> Self {
                assert!(
                    cell_size > 0.0 && cell_size.is_finite(),
                    "cell_size must be positive and finite"
                );
                Self {
                    cell_size,
                    inv_cell_size: 1.0 / cell_size,
                    items: Vec::new(),
                    cells: HashMap::new(),
                    seen: Vec::new(),
                    stamp: 1,
                }
            }

            #[inline]
            pub fn cell_size(&self) -> $scalar {
                self.cell_size
            }

            #[inline]
            pub fn len(&self) -> usize {
                self.items.len()
            }

            #[inline]
            pub fn is_empty(&self) -> bool {
                self.items.is_empty()
            }

            #[inline]
            fn coord(&self, v: $scalar) -> i32 {
                (v * self.inv_cell_size).floor() as i32
            }

            pub fn insert(&mut self, bounds: $aabb, value: T) {
                if bounds.is_empty() {
                    return;
                }
                let idx = self.items.len();
                self.items.push((bounds, value));
                self.seen.push(0);

                let min_x = self.coord(bounds.min.x);
                let min_y = self.coord(bounds.min.y);
                let min_z = self.coord(bounds.min.z);
                let max_x = self.coord(bounds.max.x);
                let max_y = self.coord(bounds.max.y);
                let max_z = self.coord(bounds.max.z);

                for x in min_x..=max_x {
                    for y in min_y..=max_y {
                        for z in min_z..=max_z {
                            self.cells.entry(Cell(x, y, z)).or_default().push(idx);
                        }
                    }
                }
            }

            pub fn query_aabb(&mut self, query: $aabb, out: &mut Vec<usize>) {
                out.clear();
                if query.is_empty() || self.items.is_empty() {
                    return;
                }
                self.stamp = self.stamp.wrapping_add(1);
                if self.stamp == 0 {
                    self.seen.fill(0);
                    self.stamp = 1;
                }
                let stamp = self.stamp;

                let min_x = self.coord(query.min.x);
                let min_y = self.coord(query.min.y);
                let min_z = self.coord(query.min.z);
                let max_x = self.coord(query.max.x);
                let max_y = self.coord(query.max.y);
                let max_z = self.coord(query.max.z);

                for x in min_x..=max_x {
                    for y in min_y..=max_y {
                        for z in min_z..=max_z {
                            if let Some(bucket) = self.cells.get(&Cell(x, y, z)) {
                                for &idx in bucket {
                                    if self.seen[idx] != stamp {
                                        self.seen[idx] = stamp;
                                        if self.items[idx].0.intersects(query) {
                                            out.push(idx);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            #[inline]
            pub fn get(&self, idx: usize) -> Option<&($aabb, T)> {
                self.items.get(idx)
            }

            pub fn clear(&mut self) {
                self.items.clear();
                self.cells.clear();
                self.seen.clear();
            }
        }
    };
}

impl_spatial_hash!(SpatialHash, Aabb3, f32);
impl_spatial_hash!(DSpatialHash, DAabb3, f64);

/// Invalid input to [`point_candidate_pairs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BroadphaseError {
    /// The radius is negative or non-finite. Zero is a valid query radius.
    BadRadius,
    /// The first position with a non-finite component.
    NonFinite { index: usize },
}

impl fmt::Display for BroadphaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRadius => write!(f, "broadphase radius must be finite and non-negative"),
            Self::NonFinite { index } => write!(f, "non-finite position at index {index}"),
        }
    }
}

impl std::error::Error for BroadphaseError {}

const CELL_PAD: f64 = 0.125;
const CELL_PRECISION_SCALE: f64 = 64.0 * f64::EPSILON;

type I64Cell = (i64, i64, i64);

#[inline]
fn point_cell_of(p: DVec3, size: f64) -> I64Cell {
    (
        (p.x / size).floor() as i64,
        (p.y / size).floor() as i64,
        (p.z / size).floor() as i64,
    )
}

#[inline]
fn point_cell_bounds(p: DVec3, radius: f64, size: f64) -> (I64Cell, I64Cell) {
    let inv = 1.0 / size;
    let lower = |v: f64| (((v - radius) * inv) - CELL_PAD).floor() as i64;
    let upper = |v: f64| (((v + radius) * inv) + CELL_PAD).floor() as i64;
    (
        (lower(p.x), lower(p.y), lower(p.z)),
        (upper(p.x), upper(p.y), upper(p.z)),
    )
}

/// All `(i, j)`, `i < j`, within `radius`, except pairs for which `skip(i, j)` is true.
/// Output is lexicographically sorted and preserves exact `(xx + yy) + zz <= radius * radius` order.
pub fn point_candidate_pairs(
    pos: &[DVec3],
    radius: f64,
    skip: &dyn Fn(usize, usize) -> bool,
) -> Result<Vec<(usize, usize)>, BroadphaseError> {
    if !radius.is_finite() || radius < 0.0 {
        return Err(BroadphaseError::BadRadius);
    }
    let mut largest = 0.0_f64;
    for (index, p) in pos.iter().enumerate() {
        if !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite()) {
            return Err(BroadphaseError::NonFinite { index });
        }
        largest = largest.max(p.x.abs()).max(p.y.abs()).max(p.z.abs());
    }
    if pos.len() < 2 {
        return Ok(Vec::new());
    }

    let precision_size = largest * CELL_PRECISION_SCALE;
    let size = radius.max(f64::MIN_POSITIVE.sqrt()).max(precision_size);
    let mut grid: HashMap<I64Cell, Vec<usize>> = HashMap::new();
    for (index, &p) in pos.iter().enumerate() {
        grid.entry(point_cell_of(p, size)).or_default().push(index);
    }

    let radius_squared = radius * radius;
    let unrestricted = !radius_squared.is_normal();
    let mut pairs = Vec::new();
    for (i, &p) in pos.iter().enumerate() {
        let mut visit = |indices: &[usize]| {
            for &j in indices {
                if j <= i {
                    continue;
                }
                let dx = p.x - pos[j].x;
                let dy = p.y - pos[j].y;
                let dz = p.z - pos[j].z;
                let xx = dx * dx;
                let yy = dy * dy;
                let zz = dz * dz;
                if (xx + yy) + zz <= radius_squared {
                    pairs.push((i, j));
                }
            }
        };
        if unrestricted {
            for indices in grid.values() {
                visit(indices);
            }
            continue;
        }

        let (lo, hi) = point_cell_bounds(p, radius, size);
        let cell_count =
            (hi.0 - lo.0 + 1) as u128 * (hi.1 - lo.1 + 1) as u128 * (hi.2 - lo.2 + 1) as u128;
        if cell_count > grid.len() as u128 {
            for indices in grid.values() {
                visit(indices);
            }
        } else {
            for x in lo.0..=hi.0 {
                for y in lo.1..=hi.1 {
                    for z in lo.2..=hi.2 {
                        if let Some(indices) = grid.get(&(x, y, z)) {
                            visit(indices);
                        }
                    }
                }
            }
        }
    }
    pairs.sort_unstable();
    pairs.retain(|&(i, j)| !skip(i, j));
    Ok(pairs)
}

/// Sorted, unique overlapping AABB index pairs `(i, j)` between `a` and `b` using a
/// coordinate-scaled uniform grid (handles subnormals and opposite `f64` extremes).
pub fn aabb_bipartite_pairs(a: &[DAabb3], b: &[DAabb3]) -> Vec<(u32, u32)> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let mut tot_a = a[0];
    for &bounds in &a[1..] {
        tot_a = tot_a.union(bounds);
    }
    let mut tot_b = b[0];
    for &bounds in &b[1..] {
        tot_b = tot_b.union(bounds);
    }
    if !tot_a.overlaps(tot_b) {
        return Vec::new();
    }
    let overlap = DAabb3::new(
        DVec3::new(
            tot_a.min.x.max(tot_b.min.x),
            tot_a.min.y.max(tot_b.min.y),
            tot_a.min.z.max(tot_b.min.z),
        ),
        DVec3::new(
            tot_a.max.x.min(tot_b.max.x),
            tot_a.max.y.min(tot_b.max.y),
            tot_a.max.z.min(tot_b.max.z),
        ),
    );
    let active_a: Vec<usize> = a
        .iter()
        .enumerate()
        .filter_map(|(i, bounds)| bounds.overlaps(overlap).then_some(i))
        .collect();
    if active_a.is_empty() {
        return Vec::new();
    }
    let active_b: Vec<usize> = b
        .iter()
        .enumerate()
        .filter_map(|(j, bounds)| bounds.overlaps(overlap).then_some(j))
        .collect();
    if active_b.is_empty() {
        return Vec::new();
    }

    let mut scale = 0.0_f64;
    for &i in &active_a {
        let bnd = a[i];
        scale = scale
            .max(bnd.min.x.abs())
            .max(bnd.min.y.abs())
            .max(bnd.min.z.abs())
            .max(bnd.max.x.abs())
            .max(bnd.max.y.abs())
            .max(bnd.max.z.abs());
    }
    for &j in &active_b {
        let bnd = b[j];
        scale = scale
            .max(bnd.min.x.abs())
            .max(bnd.min.y.abs())
            .max(bnd.min.z.abs())
            .max(bnd.max.x.abs())
            .max(bnd.max.y.abs())
            .max(bnd.max.z.abs());
    }
    let scale = if scale == 0.0 { 1.0 } else { scale };
    let mut origin = [f64::INFINITY; 3];
    let mut upper = [f64::NEG_INFINITY; 3];
    for &i in &active_a {
        let bmin = a[i].min.to_array();
        let bmax = a[i].max.to_array();
        for axis in 0..3 {
            origin[axis] = origin[axis].min(bmin[axis] / scale);
            upper[axis] = upper[axis].max(bmax[axis] / scale);
        }
    }
    for &j in &active_b {
        let bmin = b[j].min.to_array();
        let bmax = b[j].max.to_array();
        for axis in 0..3 {
            origin[axis] = origin[axis].min(bmin[axis] / scale);
            upper[axis] = upper[axis].max(bmax[axis] / scale);
        }
    }
    let extent = (upper[0] - origin[0])
        .max(upper[1] - origin[1])
        .max(upper[2] - origin[2]);
    let res_usize = ((active_a.len().max(active_b.len()) as f64).cbrt().ceil() as usize).clamp(1, 128);
    let stride = res_usize + 1;
    let num_cells = stride * stride * stride;
    let factor = if extent == 0.0 {
        0.0
    } else {
        (res_usize as f64) / extent
    };
    let cell = |point: DVec3| -> [usize; 3] {
        if extent == 0.0 {
            return [0, 0, 0];
        }
        let coords = point.to_array();
        std::array::from_fn(|axis| {
            let v = ((coords[axis] / scale - origin[axis]) * factor).floor();
            if v <= 0.0 {
                0
            } else {
                (v as usize).min(res_usize)
            }
        })
    };

    const LARGE_CELL_THRESHOLD: usize = 64;
    let mut counts = vec![0_u32; num_cells + 1];
    let mut b_ranges: Vec<([usize; 3], [usize; 3])> = Vec::with_capacity(active_b.len());
    let mut large_b: Vec<usize> = Vec::new();
    for (bj, &j) in active_b.iter().enumerate() {
        let lo = cell(b[j].min);
        let hi = cell(b[j].max);
        let span = (hi[0] - lo[0] + 1) * (hi[1] - lo[1] + 1) * (hi[2] - lo[2] + 1);
        if span > LARGE_CELL_THRESHOLD {
            large_b.push(bj);
            b_ranges.push(([1, 0, 0], [0, 0, 0]));
        } else {
            b_ranges.push((lo, hi));
            for x in lo[0]..=hi[0] {
                let xoff = x * stride;
                for y in lo[1]..=hi[1] {
                    let xyoff = (xoff + y) * stride;
                    for z in lo[2]..=hi[2] {
                        counts[xyoff + z + 1] += 1;
                    }
                }
            }
        }
    }
    for c in 1..counts.len() {
        counts[c] += counts[c - 1];
    }
    let total_entries = counts[num_cells] as usize;
    let mut items = vec![0_u32; total_entries];
    let mut cursor = counts[..num_cells].to_vec();
    for (bj, &(lo, hi)) in b_ranges.iter().enumerate() {
        if lo[0] > hi[0] {
            continue;
        }
        let bj_u32 = bj as u32;
        for x in lo[0]..=hi[0] {
            let xoff = x * stride;
            for y in lo[1]..=hi[1] {
                let xyoff = (xoff + y) * stride;
                for z in lo[2]..=hi[2] {
                    let c = xyoff + z;
                    let pos = cursor[c] as usize;
                    items[pos] = bj_u32;
                    cursor[c] = (pos + 1) as u32;
                }
            }
        }
    }

    let mut seen = vec![u32::MAX; active_b.len()];
    let mut pairs = Vec::new();
    for (stamp, &i) in active_a.iter().enumerate() {
        let stamp = stamp as u32;
        let ba = a[i];
        let i_u32 = i as u32;
        let start_len = pairs.len();
        for &bj in &large_b {
            let j = active_b[bj];
            if ba.overlaps(b[j]) {
                pairs.push((i_u32, j as u32));
            }
        }
        let lo = cell(ba.min);
        let hi = cell(ba.max);
        for x in lo[0]..=hi[0] {
            let xoff = x * stride;
            for y in lo[1]..=hi[1] {
                let xyoff = (xoff + y) * stride;
                for z in lo[2]..=hi[2] {
                    let c = xyoff + z;
                    let s = counts[c] as usize;
                    let e = counts[c + 1] as usize;
                    for &bj_u32 in &items[s..e] {
                        let bj = bj_u32 as usize;
                        if seen[bj] != stamp {
                            seen[bj] = stamp;
                            let j = active_b[bj];
                            if ba.overlaps(b[j]) {
                                pairs.push((i_u32, j as u32));
                            }
                        }
                    }
                }
            }
        }
        pairs[start_len..].sort_unstable_by_key(|&(_, j)| j);
    }
    pairs
}

#[inline]
fn hash_cell_u64(ix: i32, iy: i32, iz: i32, mask: usize) -> usize {
    let h = (ix as u64)
        .wrapping_mul(73_856_093)
        ^ (iy as u64).wrapping_mul(19_349_663)
        ^ (iz as u64).wrapping_mul(83_492_791);
    ((h ^ (h >> 16)) as usize) & mask
}

/// The cells that each box touches, and whether they are so many that it is kept apart.
pub fn cells_of(
    aabbs: &[(DVec3, DVec3)],
    inv_cell: f64,
    ranges: &mut [[i32; 6]],
    large: &mut [u8],
) {
    for ((&(bmin, bmax), range), large) in aabbs.iter().zip(ranges).zip(large) {
        let x0 = (bmin.x * inv_cell).floor() as i32;
        let y0 = (bmin.y * inv_cell).floor() as i32;
        let z0 = (bmin.z * inv_cell).floor() as i32;
        let x1 = (bmax.x * inv_cell).floor() as i32;
        let y1 = (bmax.y * inv_cell).floor() as i32;
        let z1 = (bmax.z * inv_cell).floor() as i32;
        *range = [x0, y0, z0, x1, y1, z1];
        let dx = (x1 - x0) + 1;
        let dy = (y1 - y0) + 1;
        let dz = (z1 - z0) + 1;
        *large = u8::from(
            dx > 20 || dy > 20 || dz > 20 || (dx as i64 * dy as i64 * dz as i64) > 512,
        );
    }
}

/// Reusable CSR-packed AABB spatial hash (`f64`, zero per-substep allocation when rebuilt).
#[derive(Debug, Clone)]
pub struct FlatAabbSpatialHash {
    inv_cell: f64,
    mask: usize,
    offsets: Vec<u32>,
    entries: Vec<u32>,
    large_items: Vec<(u32, DVec3, DVec3)>,
    item_count: usize,
    counts_scratch: Vec<u32>,
    cursor_scratch: Vec<u32>,
    cell_ranges_scratch: Vec<[i32; 6]>,
    is_large_scratch: Vec<u8>,
}

impl FlatAabbSpatialHash {
    pub fn build(aabbs: &[(DVec3, DVec3)], cell_size: f64) -> Self {
        let mut h = Self {
            inv_cell: 1.0 / cell_size.max(1e-4),
            mask: 0,
            offsets: Vec::new(),
            entries: Vec::new(),
            large_items: Vec::new(),
            item_count: 0,
            counts_scratch: Vec::new(),
            cursor_scratch: Vec::new(),
            cell_ranges_scratch: Vec::new(),
            is_large_scratch: Vec::new(),
        };
        h.rebuild(aabbs, cell_size);
        h
    }

    pub fn rebuild(&mut self, aabbs: &[(DVec3, DVec3)], cell_size: f64) {
        self.rebuild_with(aabbs, cell_size, cells_of);
    }

    /// The same, for who has several threads: `fill` gets what [`cells_of`] takes, and may call it
    /// for pieces of all four at the same time.
    pub fn rebuild_with(
        &mut self,
        aabbs: &[(DVec3, DVec3)],
        cell_size: f64,
        fill: impl FnOnce(&[(DVec3, DVec3)], f64, &mut [[i32; 6]], &mut [u8]),
    ) {
        let cell = cell_size.max(1e-4);
        let inv_cell = 1.0 / cell;
        let item_count = aabbs.len();
        let buckets = (item_count.saturating_mul(2)).max(256).next_power_of_two();
        let mask = buckets - 1;

        self.inv_cell = inv_cell;
        self.mask = mask;
        self.item_count = item_count;

        self.counts_scratch.resize(buckets, 0);
        self.counts_scratch.fill(0);
        self.large_items.clear();
        self.cell_ranges_scratch.resize(item_count, [0; 6]);
        self.is_large_scratch.resize(item_count, 0);

        let (ranges, large) = (&mut self.cell_ranges_scratch, &mut self.is_large_scratch);
        fill(aabbs, inv_cell, ranges, large);

        for idx in 0..item_count {
            if self.is_large_scratch[idx] != 0 {
                let (bmin, bmax) = aabbs[idx];
                self.large_items.push((idx as u32, bmin, bmax));
            } else {
                let [x0, y0, z0, x1, y1, z1] = self.cell_ranges_scratch[idx];
                for ix in x0..=x1 {
                    for iy in y0..=y1 {
                        for iz in z0..=z1 {
                            self.counts_scratch[hash_cell_u64(ix, iy, iz, mask)] += 1;
                        }
                    }
                }
            }
        }

        self.offsets.resize(buckets + 1, 0);
        self.offsets[0] = 0;
        for i in 0..buckets {
            self.offsets[i + 1] = self.offsets[i] + self.counts_scratch[i];
        }
        let total_entries = self.offsets[buckets] as usize;
        self.entries.resize(total_entries, 0);
        self.cursor_scratch.resize(buckets, 0);
        self.cursor_scratch.copy_from_slice(&self.offsets[..buckets]);

        for (idx, r) in self.cell_ranges_scratch.iter().enumerate() {
            if self.is_large_scratch[idx] != 0 {
                continue;
            }
            for ix in r[0]..=r[3] {
                for iy in r[1]..=r[4] {
                    for iz in r[2]..=r[5] {
                        let b = hash_cell_u64(ix, iy, iz, mask);
                        let pos = self.cursor_scratch[b] as usize;
                        self.entries[pos] = idx as u32;
                        self.cursor_scratch[b] += 1;
                    }
                }
            }
        }
    }

    #[inline]
    pub fn item_count(&self) -> usize {
        self.item_count
    }

    #[inline]
    pub fn large_count(&self) -> usize {
        self.large_items.len()
    }

    /// Collect candidate item indices overlapping `[min, max]`.
    pub fn query_aabb(
        &self,
        min: DVec3,
        max: DVec3,
        stamp: &mut [u32],
        stamp_id: u32,
        out: &mut Vec<u32>,
    ) {
        out.clear();
        self.query_aabb_append(min, max, stamp, stamp_id, out);
    }

    pub fn query_aabb_append(
        &self,
        min: DVec3,
        max: DVec3,
        stamp: &mut [u32],
        stamp_id: u32,
        out: &mut Vec<u32>,
    ) {
        if self.item_count == 0 {
            return;
        }
        for &(idx, bmin, bmax) in &self.large_items {
            if bmax.x < min.x
                || bmin.x > max.x
                || bmax.y < min.y
                || bmin.y > max.y
                || bmax.z < min.z
                || bmin.z > max.z
            {
                continue;
            }
            let ui = idx as usize;
            if stamp[ui] != stamp_id {
                stamp[ui] = stamp_id;
                out.push(idx);
            }
        }

        let x0 = (min.x * self.inv_cell).floor() as i32;
        let y0 = (min.y * self.inv_cell).floor() as i32;
        let z0 = (min.z * self.inv_cell).floor() as i32;
        let x1 = (max.x * self.inv_cell).floor() as i32;
        let y1 = (max.y * self.inv_cell).floor() as i32;
        let z1 = (max.z * self.inv_cell).floor() as i32;

        let dx = (x1 - x0).saturating_add(1).max(0) as i64;
        let dy = (y1 - y0).saturating_add(1).max(0) as i64;
        let dz = (z1 - z0).saturating_add(1).max(0) as i64;
        if dx * dy * dz > 4096 {
            for (idx, s) in stamp.iter_mut().enumerate().take(self.item_count) {
                if *s != stamp_id {
                    *s = stamp_id;
                    out.push(idx as u32);
                }
            }
            return;
        }

        for ix in x0..=x1 {
            for iy in y0..=y1 {
                for iz in z0..=z1 {
                    let b = hash_cell_u64(ix, iy, iz, self.mask);
                    let start = self.offsets[b] as usize;
                    let end = self.offsets[b + 1] as usize;
                    for &idx in &self.entries[start..end] {
                        let ui = idx as usize;
                        if stamp[ui] != stamp_id {
                            stamp[ui] = stamp_id;
                            out.push(idx);
                        }
                    }
                }
            }
        }
    }
}

/// Reusable CSR-packed point spatial hash (`f64`, zero per-substep allocation when rebuilt).
#[derive(Debug, Clone)]
pub struct FlatPointSpatialHash {
    inv_cell: f64,
    mask: usize,
    offsets: Vec<u32>,
    entries: Vec<u32>,
    point_count: usize,
    counts_scratch: Vec<u32>,
    cursor_scratch: Vec<u32>,
    cell_ids_scratch: Vec<usize>,
}

impl FlatPointSpatialHash {
    pub fn build(points: &[DVec3], cell_size: f64) -> Self {
        let mut h = Self {
            inv_cell: 1.0 / cell_size.max(1e-4),
            mask: 0,
            offsets: Vec::new(),
            entries: Vec::new(),
            point_count: 0,
            counts_scratch: Vec::new(),
            cursor_scratch: Vec::new(),
            cell_ids_scratch: Vec::new(),
        };
        h.rebuild(points, cell_size);
        h
    }

    pub fn rebuild(&mut self, points: &[DVec3], cell_size: f64) {
        let cell = cell_size.max(1e-4);
        let inv_cell = 1.0 / cell;
        let point_count = points.len();
        let buckets = (point_count.saturating_mul(2)).max(256).next_power_of_two();
        let mask = buckets - 1;

        self.inv_cell = inv_cell;
        self.mask = mask;
        self.point_count = point_count;

        self.counts_scratch.resize(buckets, 0);
        self.counts_scratch.fill(0);
        self.cell_ids_scratch.clear();
        self.cell_ids_scratch
            .reserve(point_count.saturating_sub(self.cell_ids_scratch.capacity()));
        for &p in points {
            let ix = (p.x * inv_cell).floor() as i32;
            let iy = (p.y * inv_cell).floor() as i32;
            let iz = (p.z * inv_cell).floor() as i32;
            let b = hash_cell_u64(ix, iy, iz, mask);
            self.counts_scratch[b] += 1;
            self.cell_ids_scratch.push(b);
        }

        self.offsets.resize(buckets + 1, 0);
        self.offsets[0] = 0;
        for i in 0..buckets {
            self.offsets[i + 1] = self.offsets[i] + self.counts_scratch[i];
        }
        self.entries.resize(point_count, 0);
        self.cursor_scratch.resize(buckets, 0);
        self.cursor_scratch.copy_from_slice(&self.offsets[..buckets]);
        for (idx, &b) in self.cell_ids_scratch.iter().enumerate() {
            let pos = self.cursor_scratch[b] as usize;
            self.entries[pos] = idx as u32;
            self.cursor_scratch[b] += 1;
        }
    }

    pub fn query_radius(&self, p: DVec3, radius: f64, out: &mut Vec<u32>) {
        out.clear();
        if self.point_count == 0 {
            return;
        }
        let x0 = ((p.x - radius) * self.inv_cell).floor() as i32;
        let y0 = ((p.y - radius) * self.inv_cell).floor() as i32;
        let z0 = ((p.z - radius) * self.inv_cell).floor() as i32;
        let x1 = ((p.x + radius) * self.inv_cell).floor() as i32;
        let y1 = ((p.y + radius) * self.inv_cell).floor() as i32;
        let z1 = ((p.z + radius) * self.inv_cell).floor() as i32;

        for ix in x0..=x1 {
            for iy in y0..=y1 {
                for iz in z0..=z1 {
                    let b = hash_cell_u64(ix, iy, iz, self.mask);
                    let start = self.offsets[b] as usize;
                    let end = self.offsets[b + 1] as usize;
                    out.extend_from_slice(&self.entries[start..end]);
                }
            }
        }
    }
}

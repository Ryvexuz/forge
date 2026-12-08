use rigid_body::Vec3;

#[inline]
fn hash_cell(ix: i32, iy: i32, iz: i32, mask: usize) -> usize {
    let h = (ix as u64)
        .wrapping_mul(73_856_093)
        ^ (iy as u64).wrapping_mul(19_349_663)
        ^ (iz as u64).wrapping_mul(83_492_791);
    ((h ^ (h >> 16)) as usize) & mask
}

#[derive(Debug, Clone)]
pub struct AabbSpatialHash {
    inv_cell: f64,
    mask: usize,
    offsets: Vec<u32>,
    entries: Vec<u32>,
    large_items: Vec<(u32, Vec3, Vec3)>,
    item_count: usize,
    // Reusable scratch storage to avoid per-substep heap allocations
    counts_scratch: Vec<u32>,
    cursor_scratch: Vec<u32>,
    cell_ranges_scratch: Vec<[i32; 6]>,
    is_large_scratch: Vec<u8>,
}

impl AabbSpatialHash {
    pub fn build(aabbs: &[(Vec3, Vec3)], cell_size: f64) -> Self {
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
        h.rebuild(aabbs, cell_size, 1);
        h
    }

    pub fn rebuild(&mut self, aabbs: &[(Vec3, Vec3)], cell_size: f64, threads: usize) {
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

        if item_count >= 4096 && threads > 1 {
            let t = threads.min(8);
            let chunk = item_count.div_ceil(t);
            std::thread::scope(|scope| {
                let mut rem_r = self.cell_ranges_scratch.as_mut_slice();
                let mut rem_l = self.is_large_scratch.as_mut_slice();
                let mut off = 0usize;
                while off < item_count {
                    let take = chunk.min(item_count - off);
                    let a_slice = &aabbs[off..off + take];
                    let (r_head, r_tail) = rem_r.split_at_mut(take);
                    let (l_head, l_tail) = rem_l.split_at_mut(take);
                    rem_r = r_tail;
                    rem_l = l_tail;
                    off += take;
                    scope.spawn(move || {
                        for (i, &(bmin, bmax)) in a_slice.iter().enumerate() {
                            let x0 = (bmin.x * inv_cell).floor() as i32;
                            let y0 = (bmin.y * inv_cell).floor() as i32;
                            let z0 = (bmin.z * inv_cell).floor() as i32;
                            let x1 = (bmax.x * inv_cell).floor() as i32;
                            let y1 = (bmax.y * inv_cell).floor() as i32;
                            let z1 = (bmax.z * inv_cell).floor() as i32;
                            r_head[i] = [x0, y0, z0, x1, y1, z1];
                            let dx = (x1 - x0) + 1;
                            let dy = (y1 - y0) + 1;
                            let dz = (z1 - z0) + 1;
                            l_head[i] = if dx > 20
                                || dy > 20
                                || dz > 20
                                || (dx as i64 * dy as i64 * dz as i64) > 512
                            {
                                1
                            } else {
                                0
                            };
                        }
                    });
                }
            });
        } else {
            for (idx, &(bmin, bmax)) in aabbs.iter().enumerate() {
                let x0 = (bmin.x * inv_cell).floor() as i32;
                let y0 = (bmin.y * inv_cell).floor() as i32;
                let z0 = (bmin.z * inv_cell).floor() as i32;
                let x1 = (bmax.x * inv_cell).floor() as i32;
                let y1 = (bmax.y * inv_cell).floor() as i32;
                let z1 = (bmax.z * inv_cell).floor() as i32;
                self.cell_ranges_scratch[idx] = [x0, y0, z0, x1, y1, z1];
                let dx = (x1 - x0) + 1;
                let dy = (y1 - y0) + 1;
                let dz = (z1 - z0) + 1;
                self.is_large_scratch[idx] = if dx > 20
                    || dy > 20
                    || dz > 20
                    || (dx as i64 * dy as i64 * dz as i64) > 512
                {
                    1
                } else {
                    0
                };
            }
        }

        for idx in 0..item_count {
            if self.is_large_scratch[idx] != 0 {
                let (bmin, bmax) = aabbs[idx];
                self.large_items.push((idx as u32, bmin, bmax));
            } else {
                let [x0, y0, z0, x1, y1, z1] = self.cell_ranges_scratch[idx];
                for ix in x0..=x1 {
                    for iy in y0..=y1 {
                        for iz in z0..=z1 {
                            self.counts_scratch[hash_cell(ix, iy, iz, mask)] += 1;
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
                        let b = hash_cell(ix, iy, iz, mask);
                        let pos = self.cursor_scratch[b] as usize;
                        self.entries[pos] = idx as u32;
                        self.cursor_scratch[b] += 1;
                    }
                }
            }
        }
    }

    pub fn item_count(&self) -> usize {
        self.item_count
    }

    pub fn large_count(&self) -> usize {
        self.large_items.len()
    }

    /// Collects candidate item indices overlapping `[min, max]`.
    /// `stamp` must have length `>= self.item_count()`, and `stamp_id` must be strictly > 0
    /// and unique across calls before wrapping.
    pub fn query_aabb(
        &self,
        min: Vec3,
        max: Vec3,
        stamp: &mut [u32],
        stamp_id: u32,
        out: &mut Vec<u32>,
    ) {
        out.clear();
        self.query_aabb_append(min, max, stamp, stamp_id, out);
    }

    pub fn query_aabb_append(
        &self,
        min: Vec3,
        max: Vec3,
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

        // Guard against degenerate giant queries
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
                    let b = hash_cell(ix, iy, iz, self.mask);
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

#[derive(Debug, Clone)]
pub struct PointSpatialHash {
    inv_cell: f64,
    mask: usize,
    offsets: Vec<u32>,
    entries: Vec<u32>,
    point_count: usize,
    counts_scratch: Vec<u32>,
    cursor_scratch: Vec<u32>,
    cell_ids_scratch: Vec<usize>,
}

impl PointSpatialHash {
    pub fn build(points: &[Vec3], cell_size: f64) -> Self {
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

    pub fn rebuild(&mut self, points: &[Vec3], cell_size: f64) {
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
        self.cell_ids_scratch.reserve(point_count.saturating_sub(self.cell_ids_scratch.capacity()));
        for &p in points {
            let ix = (p.x * inv_cell).floor() as i32;
            let iy = (p.y * inv_cell).floor() as i32;
            let iz = (p.z * inv_cell).floor() as i32;
            let b = hash_cell(ix, iy, iz, mask);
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

    pub fn query_radius(&self, p: Vec3, radius: f64, out: &mut Vec<u32>) {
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
                    let b = hash_cell(ix, iy, iz, self.mask);
                    let start = self.offsets[b] as usize;
                    let end = self.offsets[b + 1] as usize;
                    out.extend_from_slice(&self.entries[start..end]);
                }
            }
        }
    }
}

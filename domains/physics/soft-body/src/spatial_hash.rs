use foundation::spatial_hash::{FlatAabbSpatialHash, FlatPointSpatialHash, cells_of};
use foundation::vec::DVec3;
use rigid_body::Vec3;

#[inline(always)]
fn to_dvec3(v: Vec3) -> DVec3 {
    DVec3::new(v.x, v.y, v.z)
}

#[derive(Debug, Clone)]
pub struct AabbSpatialHash {
    inner: FlatAabbSpatialHash,
    aabbs_scratch: Vec<(DVec3, DVec3)>,
}

impl AabbSpatialHash {
    pub fn build(aabbs: &[(Vec3, Vec3)], cell_size: f64) -> Self {
        let mut h = Self {
            inner: FlatAabbSpatialHash::build(&[], cell_size),
            aabbs_scratch: Vec::new(),
        };
        h.rebuild(aabbs, cell_size, 1);
        h
    }

    pub fn rebuild(&mut self, aabbs: &[(Vec3, Vec3)], cell_size: f64, threads: usize) {
        self.aabbs_scratch.clear();
        self.aabbs_scratch
            .extend(aabbs.iter().map(|&(bmin, bmax)| (to_dvec3(bmin), to_dvec3(bmax))));
        self.inner
            .rebuild_with(&self.aabbs_scratch, cell_size, |boxes, inv_cell, ranges, large| {
                if boxes.len() < 4096 || threads < 2 {
                    return cells_of(boxes, inv_cell, ranges, large);
                }
                let share = boxes.len().div_ceil(threads.min(8));
                threads::scope(|scope| {
                    let parts = boxes.chunks(share).zip(ranges.chunks_mut(share));
                    for ((boxes, ranges), large) in parts.zip(large.chunks_mut(share)) {
                        scope.spawn(move || cells_of(boxes, inv_cell, ranges, large));
                    }
                });
            });
    }

    #[inline]
    pub fn item_count(&self) -> usize {
        self.inner.item_count()
    }

    #[inline]
    pub fn large_count(&self) -> usize {
        self.inner.large_count()
    }

    /// Collects candidate item indices overlapping `[min, max]`.
    /// `stamp` must have length `>= self.item_count()`, and `stamp_id` must be strictly > 0
    /// and unique across calls before wrapping.
    #[inline]
    pub fn query_aabb(
        &self,
        min: Vec3,
        max: Vec3,
        stamp: &mut [u32],
        stamp_id: u32,
        out: &mut Vec<u32>,
    ) {
        self.inner
            .query_aabb(to_dvec3(min), to_dvec3(max), stamp, stamp_id, out);
    }

    #[inline]
    pub fn query_aabb_append(
        &self,
        min: Vec3,
        max: Vec3,
        stamp: &mut [u32],
        stamp_id: u32,
        out: &mut Vec<u32>,
    ) {
        self.inner
            .query_aabb_append(to_dvec3(min), to_dvec3(max), stamp, stamp_id, out);
    }
}

#[derive(Debug, Clone)]
pub struct PointSpatialHash {
    inner: FlatPointSpatialHash,
    points_scratch: Vec<DVec3>,
}

impl PointSpatialHash {
    pub fn build(points: &[Vec3], cell_size: f64) -> Self {
        let mut h = Self {
            inner: FlatPointSpatialHash::build(&[], cell_size),
            points_scratch: Vec::new(),
        };
        h.rebuild(points, cell_size);
        h
    }

    pub fn rebuild(&mut self, points: &[Vec3], cell_size: f64) {
        self.points_scratch.clear();
        self.points_scratch.extend(points.iter().copied().map(to_dvec3));
        self.inner.rebuild(&self.points_scratch, cell_size);
    }

    #[inline]
    pub fn query_radius(&self, p: Vec3, radius: f64, out: &mut Vec<u32>) {
        self.inner.query_radius(to_dvec3(p), radius, out);
    }
}

//! Bounding Volume Hierarchy (BVH) over triangles for `closest_hit`, `any_hit`, and AABB queries.

use crate::aabb::{Aabb3, DAabb3};
use crate::intersect::{dray_triangle, ray_triangle, DRay, DTriangle, Ray, Triangle};
use crate::vec::{DVec3, Vec3};

const LEAF_CAP: usize = 4;
const SAH_BINS: usize = 8;
const MAX_SAH_DEPTH: usize = 32;

macro_rules! impl_bvh {
    (
        $bvh:ident, $hit:ident, $node:ident, $prim:ident,
        $tri:ident, $ray:ident, $aabb:ident, $vec3:ident, $scalar:ty,
        $eps:expr, $inf:expr, $max_finite:expr,
        $ray_tri:ident
    ) => {
        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct $hit {
            pub tri_index: usize,
            pub t: $scalar,
            pub u: $scalar,
            pub v: $scalar,
        }

        /// Compact BVH node: 32 bytes for `f32`, 56 bytes for `f64`.
        ///
        /// When `count > 0`, this is a leaf covering `indices[right_or_start..right_or_start + count]`.
        /// When `count == 0`, this is an interior node with `left = node_idx + 1` and `right = right_or_start`.
        #[derive(Clone, Copy)]
        struct $node {
            bounds: $aabb,
            right_or_start: u32,
            count: u32,
        }

        #[derive(Clone, Copy)]
        struct $prim {
            bounds: $aabb,
            centroid: $vec3,
            tri_idx: u32,
        }

        pub struct $bvh {
            triangles: Vec<$tri>,
            indices: Vec<u32>,
            nodes: Vec<$node>,
        }

        impl $bvh {
            pub fn build(triangles: Vec<$tri>) -> Self {
                let n = triangles.len();
                assert!(n <= u32::MAX as usize, "BVH supports at most u32::MAX triangles");
                if n == 0 {
                    return Self {
                        triangles,
                        indices: Vec::new(),
                        nodes: Vec::new(),
                    };
                }

                let mut prims = Vec::with_capacity(n);
                let mut root_bounds = $aabb::EMPTY;
                let mut root_cent = $aabb::EMPTY;
                let third: $scalar = 1.0 / 3.0;
                for (i, &t) in triangles.iter().enumerate() {
                    let b = $aabb::new(t.a.min(t.b).min(t.c), t.a.max(t.b).max(t.c));
                    let c = (t.a + t.b + t.c) * third;
                    root_bounds = root_bounds.union(b);
                    root_cent = root_cent.expand_point(c);
                    prims.push($prim {
                        bounds: b,
                        centroid: c,
                        tri_idx: i as u32,
                    });
                }

                let mut nodes = Vec::with_capacity(n * 2);
                Self::build_node(&mut prims, 0, n, root_bounds, root_cent, 0, &mut nodes);
                let indices = prims.iter().map(|p| p.tri_idx).collect();
                Self {
                    triangles,
                    indices,
                    nodes,
                }
            }

            #[inline]
            pub fn len(&self) -> usize {
                self.triangles.len()
            }

            #[inline]
            pub fn is_empty(&self) -> bool {
                self.triangles.is_empty()
            }

            #[inline]
            pub fn bounds(&self) -> Option<$aabb> {
                self.nodes.first().map(|n| n.bounds)
            }

            #[inline]
            pub fn triangles(&self) -> &[$tri] {
                &self.triangles
            }

            #[inline]
            fn tri_bounds(&self, tri_idx: usize) -> $aabb {
                let t = self.triangles[tri_idx];
                $aabb::new(t.a.min(t.b).min(t.c), t.a.max(t.b).max(t.c))
            }

            #[inline(always)]
            fn axis_coord(v: $vec3, axis: usize) -> $scalar {
                match axis {
                    0 => v.x,
                    1 => v.y,
                    _ => v.z,
                }
            }

            fn build_node(
                prims: &mut [$prim],
                start: usize,
                end: usize,
                bounds: $aabb,
                centroid_bounds: $aabb,
                depth: usize,
                nodes: &mut Vec<$node>,
            ) -> usize {
                let node_idx = nodes.len();
                let count = end - start;
                if count <= LEAF_CAP {
                    nodes.push($node {
                        bounds,
                        right_or_start: start as u32,
                        count: count as u32,
                    });
                    return node_idx;
                }

                let ext = centroid_bounds.size();
                let best_axis = if ext.x >= ext.y && ext.x >= ext.z {
                    0
                } else if ext.y >= ext.z {
                    1
                } else {
                    2
                };

                let mut split = start;
                let mut left_bounds = $aabb::EMPTY;
                let mut left_cent = $aabb::EMPTY;
                let mut right_bounds = $aabb::EMPTY;
                let mut right_cent = $aabb::EMPTY;

                if depth < MAX_SAH_DEPTH {
                    let cmin = Self::axis_coord(centroid_bounds.min, best_axis);
                    let cmax = Self::axis_coord(centroid_bounds.max, best_axis);
                    let span = cmax - cmin;
                    let mut split_coord = 0.5 * (cmin + cmax);

                    if count > 32 && span > 0.0 && span.is_finite() {
                        // Single-axis binned SAH along the longest centroid extent.
                        let scale = (SAH_BINS as $scalar) / span;
                        let mut bin_bounds = [$aabb::EMPTY; SAH_BINS];
                        let mut bin_counts = [0_u32; SAH_BINS];
                        for p in &prims[start..end] {
                            let c = Self::axis_coord(p.centroid, best_axis);
                            let b = (((c - cmin) * scale) as usize).min(SAH_BINS - 1);
                            bin_bounds[b] = bin_bounds[b].union(p.bounds);
                            bin_counts[b] += 1;
                        }

                        let mut left_area = [0.0 as $scalar; SAH_BINS - 1];
                        let mut left_cnt = [0_u32; SAH_BINS - 1];
                        let mut acc_b = $aabb::EMPTY;
                        let mut acc_c = 0_u32;
                        for i in 0..(SAH_BINS - 1) {
                            acc_b = acc_b.union(bin_bounds[i]);
                            acc_c += bin_counts[i];
                            left_area[i] = acc_b.surface_area();
                            left_cnt[i] = acc_c;
                        }

                        let mut best_cost = $inf;
                        let mut acc_rb = $aabb::EMPTY;
                        let mut acc_rc = 0_u32;
                        for i in (1..SAH_BINS).rev() {
                            acc_rb = acc_rb.union(bin_bounds[i]);
                            acc_rc += bin_counts[i];
                            let lc = left_cnt[i - 1];
                            if lc == 0 || acc_rc == 0 {
                                continue;
                            }
                            let cost = (lc as $scalar) * left_area[i - 1]
                                + (acc_rc as $scalar) * acc_rb.surface_area();
                            if cost < best_cost {
                                best_cost = cost;
                                split_coord =
                                    cmin + (i as $scalar) * (span / (SAH_BINS as $scalar));
                            }
                        }
                    }

                    // Single-pass Hoare partition that also computes both children's bounds.
                    let mut i = start;
                    let mut j = end;
                    while i < j {
                        let p = prims[i];
                        if Self::axis_coord(p.centroid, best_axis) < split_coord {
                            left_bounds = left_bounds.union(p.bounds);
                            left_cent = left_cent.expand_point(p.centroid);
                            i += 1;
                        } else {
                            while j > i + 1 {
                                let q = prims[j - 1];
                                if Self::axis_coord(q.centroid, best_axis) < split_coord {
                                    break;
                                }
                                right_bounds = right_bounds.union(q.bounds);
                                right_cent = right_cent.expand_point(q.centroid);
                                j -= 1;
                            }
                            j -= 1;
                            right_bounds = right_bounds.union(p.bounds);
                            right_cent = right_cent.expand_point(p.centroid);
                            if i < j {
                                let q = prims[j];
                                left_bounds = left_bounds.union(q.bounds);
                                left_cent = left_cent.expand_point(q.centroid);
                                prims[i] = q;
                                prims[j] = p;
                                i += 1;
                            }
                        }
                    }
                    split = i;
                }

                // Halving the space can peel off one triangle at a time when their sizes
                // shrink toward a point. Halving the count then keeps the tree shallow
                // enough for the fixed stacks of the queries.
                if split == start || split == end || depth >= MAX_SAH_DEPTH {
                    split = start + count / 2;
                    left_bounds = $aabb::EMPTY;
                    left_cent = $aabb::EMPTY;
                    for p in &prims[start..split] {
                        left_bounds = left_bounds.union(p.bounds);
                        left_cent = left_cent.expand_point(p.centroid);
                    }
                    right_bounds = $aabb::EMPTY;
                    right_cent = $aabb::EMPTY;
                    for p in &prims[split..end] {
                        right_bounds = right_bounds.union(p.bounds);
                        right_cent = right_cent.expand_point(p.centroid);
                    }
                }

                nodes.push($node {
                    bounds,
                    right_or_start: 0,
                    count: 0,
                });
                let left = Self::build_node(
                    prims,
                    start,
                    split,
                    left_bounds,
                    left_cent,
                    depth + 1,
                    nodes,
                );
                debug_assert_eq!(left, node_idx + 1);
                let right = Self::build_node(
                    prims,
                    split,
                    end,
                    right_bounds,
                    right_cent,
                    depth + 1,
                    nodes,
                );
                nodes[node_idx].right_or_start = right as u32;
                node_idx
            }

            #[inline(always)]
            fn prep_ray(ray: $ray) -> ($vec3, $vec3, [bool; 3]) {
                let inv_x = if ray.dir.x.abs() <= $eps { $inf } else { 1.0 / ray.dir.x };
                let inv_y = if ray.dir.y.abs() <= $eps { $inf } else { 1.0 / ray.dir.y };
                let inv_z = if ray.dir.z.abs() <= $eps { $inf } else { 1.0 / ray.dir.z };
                let inv = $vec3::new(inv_x, inv_y, inv_z);
                let neg = [inv_x < 0.0, inv_y < 0.0, inv_z < 0.0];
                (ray.origin, inv, neg)
            }

            #[inline(always)]
            fn slab_hit(
                origin: $vec3,
                inv_dir: $vec3,
                neg: [bool; 3],
                bounds: $aabb,
                t_max: $scalar,
            ) -> Option<$scalar> {
                let tmax_init = t_max.min($max_finite);
                let tx1 = (bounds.min.x - origin.x) * inv_dir.x;
                let tx2 = (bounds.max.x - origin.x) * inv_dir.x;
                let (tnx, tfx) = if neg[0] { (tx2, tx1) } else { (tx1, tx2) };

                let ty1 = (bounds.min.y - origin.y) * inv_dir.y;
                let ty2 = (bounds.max.y - origin.y) * inv_dir.y;
                let (tny, tfy) = if neg[1] { (ty2, ty1) } else { (ty1, ty2) };

                let tz1 = (bounds.min.z - origin.z) * inv_dir.z;
                let tz2 = (bounds.max.z - origin.z) * inv_dir.z;
                let (tnz, tfz) = if neg[2] { (tz2, tz1) } else { (tz1, tz2) };

                let tmin = (0.0 as $scalar).max(tnx).max(tny).max(tnz);
                let tmax = tmax_init.min(tfx).min(tfy).min(tfz);
                if tmin <= tmax { Some(tmin) } else { None }
            }

            pub fn closest_hit(&self, ray: $ray, t_max: $scalar) -> Option<$hit> {
                if self.nodes.is_empty() || t_max < 0.0 || t_max.is_nan() {
                    return None;
                }
                let (origin, inv_dir, neg) = Self::prep_ray(ray);
                let mut best_t = t_max;
                Self::slab_hit(origin, inv_dir, neg, self.nodes[0].bounds, best_t)?;

                let mut best: Option<$hit> = None;
                let mut stack = [(0_u32, 0.0 as $scalar); 64];
                let mut sp = 0_usize;
                let mut node_idx = 0_usize;

                loop {
                    let node = &self.nodes[node_idx];
                    if node.count > 0 {
                        let start = node.right_or_start as usize;
                        let end = start + node.count as usize;
                        for &tri_idx in &self.indices[start..end] {
                            let idx = tri_idx as usize;
                            if let Some((t, u, v)) = $ray_tri(ray, self.triangles[idx]) {
                                if t <= best_t {
                                    best_t = t;
                                    best = Some($hit {
                                        tri_index: idx,
                                        t,
                                        u,
                                        v,
                                    });
                                }
                            }
                        }
                    } else {
                        let left = node_idx + 1;
                        let right = node.right_or_start as usize;
                        let d_left =
                            Self::slab_hit(origin, inv_dir, neg, self.nodes[left].bounds, best_t);
                        let d_right =
                            Self::slab_hit(origin, inv_dir, neg, self.nodes[right].bounds, best_t);
                        match (d_left, d_right) {
                            (Some(tl), Some(tr)) => {
                                if tl < tr {
                                    stack[sp] = (right as u32, tr);
                                    sp += 1;
                                    node_idx = left;
                                    continue;
                                } else {
                                    stack[sp] = (left as u32, tl);
                                    sp += 1;
                                    node_idx = right;
                                    continue;
                                }
                            }
                            (Some(_), None) => {
                                node_idx = left;
                                continue;
                            }
                            (None, Some(_)) => {
                                node_idx = right;
                                continue;
                            }
                            (None, None) => {}
                        }
                    }

                    loop {
                        if sp == 0 {
                            return best;
                        }
                        sp -= 1;
                        let (next_idx, t_near) = stack[sp];
                        if t_near <= best_t {
                            node_idx = next_idx as usize;
                            break;
                        }
                    }
                }
            }

            pub fn any_hit(&self, ray: $ray, t_max: $scalar) -> bool {
                if self.nodes.is_empty() || t_max < 0.0 || t_max.is_nan() {
                    return false;
                }
                let (origin, inv_dir, neg) = Self::prep_ray(ray);
                if Self::slab_hit(origin, inv_dir, neg, self.nodes[0].bounds, t_max).is_none() {
                    return false;
                }

                let mut stack = [0_u32; 64];
                let mut sp = 0_usize;
                let mut node_idx = 0_usize;

                loop {
                    let node = &self.nodes[node_idx];
                    if node.count > 0 {
                        let start = node.right_or_start as usize;
                        let end = start + node.count as usize;
                        for &tri_idx in &self.indices[start..end] {
                            let idx = tri_idx as usize;
                            if let Some((t, _, _)) = $ray_tri(ray, self.triangles[idx]) {
                                if t <= t_max {
                                    return true;
                                }
                            }
                        }
                    } else {
                        let left = node_idx + 1;
                        let right = node.right_or_start as usize;
                        let d_left =
                            Self::slab_hit(origin, inv_dir, neg, self.nodes[left].bounds, t_max);
                        let d_right =
                            Self::slab_hit(origin, inv_dir, neg, self.nodes[right].bounds, t_max);
                        match (d_left, d_right) {
                            (Some(tl), Some(tr)) => {
                                if tl < tr {
                                    stack[sp] = right as u32;
                                    sp += 1;
                                    node_idx = left;
                                    continue;
                                } else {
                                    stack[sp] = left as u32;
                                    sp += 1;
                                    node_idx = right;
                                    continue;
                                }
                            }
                            (Some(_), None) => {
                                node_idx = left;
                                continue;
                            }
                            (None, Some(_)) => {
                                node_idx = right;
                                continue;
                            }
                            (None, None) => {}
                        }
                    }

                    if sp == 0 {
                        return false;
                    }
                    sp -= 1;
                    node_idx = stack[sp] as usize;
                }
            }

            /// Collect triangle indices whose AABBs overlap `query`.
            pub fn query_aabb(&self, query: $aabb, out: &mut Vec<usize>) {
                out.clear();
                if self.nodes.is_empty() || query.is_empty() || !self.nodes[0].bounds.overlaps(query)
                {
                    return;
                }
                let mut stack = [0_u32; 64];
                let mut sp = 0_usize;
                let mut node_idx = 0_usize;

                loop {
                    let node = &self.nodes[node_idx];
                    if node.count > 0 {
                        let start = node.right_or_start as usize;
                        let end = start + node.count as usize;
                        for &tri_idx in &self.indices[start..end] {
                            let idx = tri_idx as usize;
                            if self.tri_bounds(idx).overlaps(query) {
                                out.push(idx);
                            }
                        }
                    } else {
                        let left = node_idx + 1;
                        let right = node.right_or_start as usize;
                        let hit_left = self.nodes[left].bounds.overlaps(query);
                        let hit_right = self.nodes[right].bounds.overlaps(query);
                        match (hit_left, hit_right) {
                            (true, true) => {
                                stack[sp] = right as u32;
                                sp += 1;
                                node_idx = left;
                                continue;
                            }
                            (true, false) => {
                                node_idx = left;
                                continue;
                            }
                            (false, true) => {
                                node_idx = right;
                                continue;
                            }
                            (false, false) => {}
                        }
                    }

                    if sp == 0 {
                        return;
                    }
                    sp -= 1;
                    node_idx = stack[sp] as usize;
                }
            }
        }
    };
}

impl_bvh!(
    Bvh,
    RayHit,
    BvhNode,
    BvhPrim,
    Triangle,
    Ray,
    Aabb3,
    Vec3,
    f32,
    1e-8_f32,
    f32::INFINITY,
    f32::MAX,
    ray_triangle
);
impl_bvh!(
    DBvh,
    DRayHit,
    DBvhNode,
    DBvhPrim,
    DTriangle,
    DRay,
    DAabb3,
    DVec3,
    f64,
    1e-12_f64,
    f64::INFINITY,
    f64::MAX,
    dray_triangle
);

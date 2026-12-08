//! Bounding Volume Hierarchy (BVH) over triangles for `closest_hit` and `any_hit` ray queries.

use crate::aabb::Aabb3;
use crate::intersect::{ray_aabb, ray_triangle, Ray, Triangle};
use crate::vec::Vec3;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RayHit {
    pub tri_index: usize,
    pub t: f32,
    pub u: f32,
    pub v: f32,
}

struct BvhNode {
    bounds: Aabb3,
    left: usize,
    right: usize,
    start: usize,
    count: usize,
}

impl BvhNode {
    #[inline]
    fn is_leaf(&self) -> bool {
        self.count > 0
    }
}

pub struct Bvh {
    triangles: Vec<Triangle>,
    indices: Vec<usize>,
    nodes: Vec<BvhNode>,
}

impl Bvh {
    pub fn build(triangles: Vec<Triangle>) -> Self {
        let n = triangles.len();
        let indices: Vec<usize> = (0..n).collect();
        let mut bvh = Self {
            triangles,
            indices,
            nodes: Vec::with_capacity(n * 2),
        };
        if n > 0 {
            bvh.build_node(0, n);
        }
        bvh
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.triangles.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.triangles.is_empty()
    }

    fn tri_bounds(&self, tri_idx: usize) -> Aabb3 {
        let t = self.triangles[tri_idx];
        Aabb3::EMPTY.expand_point(t.a).expand_point(t.b).expand_point(t.c)
    }

    fn tri_centroid(&self, tri_idx: usize) -> Vec3 {
        let t = self.triangles[tri_idx];
        (t.a + t.b + t.c) * (1.0 / 3.0)
    }

    fn build_node(&mut self, start: usize, end: usize) -> usize {
        let mut bounds = Aabb3::EMPTY;
        let mut centroid_bounds = Aabb3::EMPTY;
        for i in start..end {
            let tri_idx = self.indices[i];
            bounds = bounds.union(self.tri_bounds(tri_idx));
            centroid_bounds = centroid_bounds.expand_point(self.tri_centroid(tri_idx));
        }

        let node_idx = self.nodes.len();
        let count = end - start;
        if count <= 4 {
            self.nodes.push(BvhNode {
                bounds,
                left: 0,
                right: 0,
                start,
                count,
            });
            return node_idx;
        }

        let ext = centroid_bounds.size();
        let axis = if ext.x >= ext.y && ext.x >= ext.z {
            0
        } else if ext.y >= ext.z {
            1
        } else {
            2
        };

        let axis_val = |v: Vec3| -> f32 {
            match axis {
                0 => v.x,
                1 => v.y,
                _ => v.z,
            }
        };

        let mid_coord = 0.5 * (axis_val(centroid_bounds.min) + axis_val(centroid_bounds.max));
        let mut split = start;
        for i in start..end {
            let c = axis_val(self.tri_centroid(self.indices[i]));
            if c < mid_coord {
                self.indices.swap(i, split);
                split += 1;
            }
        }
        if split == start || split == end {
            split = start + count / 2;
        }

        self.nodes.push(BvhNode {
            bounds,
            left: 0,
            right: 0,
            start: 0,
            count: 0,
        });
        let left = self.build_node(start, split);
        let right = self.build_node(split, end);
        self.nodes[node_idx].left = left;
        self.nodes[node_idx].right = right;
        node_idx
    }

    pub fn closest_hit(&self, ray: Ray, t_max: f32) -> Option<RayHit> {
        if self.nodes.is_empty() {
            return None;
        }
        let mut best: Option<RayHit> = None;
        let mut best_t = t_max;
        let mut stack = [0_usize; 64];
        let mut sp = 0_usize;
        if ray_aabb(ray, self.nodes[0].bounds, best_t).is_some() {
            stack[sp] = 0;
            sp += 1;
        }

        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp]];
            if ray_aabb(ray, node.bounds, best_t).is_none() {
                continue;
            }
            if node.is_leaf() {
                for i in node.start..(node.start + node.count) {
                    let tri_idx = self.indices[i];
                    if let Some((t, u, v)) = ray_triangle(ray, self.triangles[tri_idx]) {
                        if t <= best_t {
                            best_t = t;
                            best = Some(RayHit { tri_index: tri_idx, t, u, v });
                        }
                    }
                }
            } else {
                let d_left = ray_aabb(ray, self.nodes[node.left].bounds, best_t);
                let d_right = ray_aabb(ray, self.nodes[node.right].bounds, best_t);
                match (d_left, d_right) {
                    (Some(tl), Some(tr)) => {
                        if tl < tr {
                            stack[sp] = node.right;
                            stack[sp + 1] = node.left;
                        } else {
                            stack[sp] = node.left;
                            stack[sp + 1] = node.right;
                        }
                        sp += 2;
                    }
                    (Some(_), None) => {
                        stack[sp] = node.left;
                        sp += 1;
                    }
                    (None, Some(_)) => {
                        stack[sp] = node.right;
                        sp += 1;
                    }
                    (None, None) => {}
                }
            }
        }
        best
    }

    pub fn any_hit(&self, ray: Ray, t_max: f32) -> bool {
        if self.nodes.is_empty() {
            return false;
        }
        let mut stack = [0_usize; 64];
        let mut sp = 0_usize;
        if ray_aabb(ray, self.nodes[0].bounds, t_max).is_some() {
            stack[sp] = 0;
            sp += 1;
        }
        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp]];
            if node.is_leaf() {
                for i in node.start..(node.start + node.count) {
                    let tri_idx = self.indices[i];
                    if let Some((t, _, _)) = ray_triangle(ray, self.triangles[tri_idx]) {
                        if t <= t_max {
                            return true;
                        }
                    }
                }
            } else {
                if ray_aabb(ray, self.nodes[node.left].bounds, t_max).is_some() {
                    stack[sp] = node.left;
                    sp += 1;
                }
                if ray_aabb(ray, self.nodes[node.right].bounds, t_max).is_some() {
                    stack[sp] = node.right;
                    sp += 1;
                }
            }
        }
        false
    }
}

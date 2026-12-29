//! Rays, planes, spheres, triangles, ray intersection tests, and closest-point queries.

use crate::aabb::{Aabb3, DAabb3};
use crate::vec::{DVec3, Vec3};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriFeature {
    Vertex(usize),
    Edge(usize),
    Face,
}

macro_rules! impl_intersect {
    (
        $ray:ident, $plane:ident, $sphere:ident, $tri:ident,
        $aabb:ident, $vec3:ident, $scalar:ty, $eps:expr, $seg_eps:expr, $tri_denom_eps:expr,
        $fn_plane:ident, $fn_sphere:ident, $fn_aabb:ident, $fn_tri:ident,
        $fn_cp_seg:ident, $fn_cp_tri:ident, $fn_cp_aabb:ident,
        $fn_cp_tri_feat:ident, $fn_cp_seg_seg:ident
    ) => {
        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct $ray {
            pub origin: $vec3,
            pub dir: $vec3,
        }

        impl $ray {
            #[inline]
            pub fn new(origin: $vec3, dir: $vec3) -> Self {
                Self { origin, dir }
            }

            #[inline]
            pub fn at(self, t: $scalar) -> $vec3 {
                self.origin + self.dir * t
            }
        }

        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct $plane {
            pub normal: $vec3,
            /// Plane equation: `normal.dot(p) + d == 0`.
            pub d: $scalar,
        }

        impl $plane {
            pub fn from_point_normal(point: $vec3, normal: $vec3) -> Self {
                let n = normal.normalize();
                Self {
                    normal: n,
                    d: -n.dot(point),
                }
            }
        }

        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct $sphere {
            pub center: $vec3,
            pub radius: $scalar,
        }

        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct $tri {
            pub a: $vec3,
            pub b: $vec3,
            pub c: $vec3,
        }

        #[inline]
        pub fn $fn_plane(ray: $ray, plane: $plane) -> Option<$scalar> {
            let denom = plane.normal.dot(ray.dir);
            if denom.abs() <= $eps {
                return None;
            }
            let t = -(plane.normal.dot(ray.origin) + plane.d) / denom;
            if t >= 0.0 {
                Some(t)
            } else {
                None
            }
        }

        pub fn $fn_sphere(ray: $ray, sphere: $sphere) -> Option<$scalar> {
            let oc = ray.origin - sphere.center;
            let a = ray.dir.dot(ray.dir);
            if a <= $eps {
                return None;
            }
            let b = oc.dot(ray.dir);
            let c = oc.dot(oc) - sphere.radius * sphere.radius;
            let disc = b * b - a * c;
            if disc < 0.0 {
                return None;
            }
            let sqrt_d = disc.sqrt();
            let t0 = (-b - sqrt_d) / a;
            if t0 >= 0.0 {
                return Some(t0);
            }
            let t1 = (-b + sqrt_d) / a;
            if t1 >= 0.0 {
                Some(t1)
            } else {
                None
            }
        }

        pub fn $fn_aabb(ray: $ray, box3: $aabb, t_max: $scalar) -> Option<$scalar> {
            if box3.is_empty() {
                return None;
            }
            let mut tmin: $scalar = 0.0;
            let mut tmax: $scalar = t_max;
            let origins = ray.origin.to_array();
            let dirs = ray.dir.to_array();
            let bmin = box3.min.to_array();
            let bmax = box3.max.to_array();

            for i in 0..3 {
                if dirs[i].abs() <= $eps {
                    if origins[i] < bmin[i] || origins[i] > bmax[i] {
                        return None;
                    }
                } else {
                    let inv_d = 1.0 / dirs[i];
                    let mut t1 = (bmin[i] - origins[i]) * inv_d;
                    let mut t2 = (bmax[i] - origins[i]) * inv_d;
                    if t1 > t2 {
                        core::mem::swap(&mut t1, &mut t2);
                    }
                    tmin = tmin.max(t1);
                    tmax = tmax.min(t2);
                    if tmin > tmax {
                        return None;
                    }
                }
            }
            Some(tmin)
        }

        /// Möller-Trumbore ray-triangle intersection (returns `(t, u, v)` for `t >= 0`).
        #[inline]
        pub fn $fn_tri(ray: $ray, tri: $tri) -> Option<($scalar, $scalar, $scalar)> {
            let e1 = tri.b - tri.a;
            let e2 = tri.c - tri.a;
            let pvec = ray.dir.cross(e2);
            let det = e1.dot(pvec);
            if det.abs() <= $eps {
                return None;
            }
            let inv_det = 1.0 / det;
            let tvec = ray.origin - tri.a;
            let u = tvec.dot(pvec) * inv_det;
            if u < 0.0 || u > 1.0 {
                return None;
            }
            let qvec = tvec.cross(e1);
            let v = ray.dir.dot(qvec) * inv_det;
            if v < 0.0 || u + v > 1.0 {
                return None;
            }
            let t = e2.dot(qvec) * inv_det;
            if t >= 0.0 {
                Some((t, u, v))
            } else {
                None
            }
        }

        #[inline]
        pub fn $fn_cp_seg(p: $vec3, a: $vec3, b: $vec3) -> $vec3 {
            let ab = b - a;
            let len_sq = ab.length_sq();
            if len_sq <= $eps {
                return a;
            }
            let t = ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0);
            a + ab * t
        }

        #[inline]
        pub fn $fn_cp_aabb(p: $vec3, box3: $aabb) -> $vec3 {
            $vec3::new(
                p.x.clamp(box3.min.x, box3.max.x),
                p.y.clamp(box3.min.y, box3.max.y),
                p.z.clamp(box3.min.z, box3.max.z),
            )
        }

        /// Real-Time Collision Detection (Ericson) closest point on triangle to `p`.
        pub fn $fn_cp_tri(p: $vec3, tri: $tri) -> $vec3 {
            let (a, b, c) = (tri.a, tri.b, tri.c);
            let ab = b - a;
            let ac = c - a;
            let ap = p - a;

            let d1 = ab.dot(ap);
            let d2 = ac.dot(ap);
            if d1 <= 0.0 && d2 <= 0.0 {
                return a;
            }

            let bp = p - b;
            let d3 = ab.dot(bp);
            let d4 = ac.dot(bp);
            if d3 >= 0.0 && d4 <= d3 {
                return b;
            }

            let vc = d1 * d4 - d3 * d2;
            if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
                let v = d1 / (d1 - d3);
                return a + ab * v;
            }

            let cp = p - c;
            let d5 = ab.dot(cp);
            let d6 = ac.dot(cp);
            if d6 >= 0.0 && d5 <= d6 {
                return c;
            }

            let vb = d5 * d2 - d1 * d6;
            if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
                let w = d2 / (d2 - d6);
                return a + ac * w;
            }

            let va = d3 * d6 - d5 * d4;
            if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
                let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
                return b + (c - b) * w;
            }

            let denom = 1.0 / (va + vb + vc);
            let v = vb * denom;
            let w = vc * denom;
            a + ab * v + ac * w
        }

        /// Closest point on triangle `(a, b, c)` to `p` with barycentric coordinates and Voronoi feature.
        pub fn $fn_cp_tri_feat(
            p: $vec3,
            a: $vec3,
            b: $vec3,
            c: $vec3,
        ) -> ($vec3, [$scalar; 3], TriFeature) {
            let ab = b - a;
            let ac = c - a;
            let ap = p - a;

            let d1 = ab.dot(ap);
            let d2 = ac.dot(ap);
            if d1 <= 0.0 && d2 <= 0.0 {
                return (a, [1.0, 0.0, 0.0], TriFeature::Vertex(0));
            }

            let bp = p - b;
            let d3 = ab.dot(bp);
            let d4 = ac.dot(bp);
            if d3 >= 0.0 && d4 <= d3 {
                return (b, [0.0, 1.0, 0.0], TriFeature::Vertex(1));
            }

            let vc = d1 * d4 - d3 * d2;
            if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
                let denom = d1 - d3;
                let v = if denom.abs() > $seg_eps { d1 / denom } else { 0.0 };
                return (a + ab * v, [1.0 - v, v, 0.0], TriFeature::Edge(0));
            }

            let cp = p - c;
            let d5 = ab.dot(cp);
            let d6 = ac.dot(cp);
            if d6 >= 0.0 && d5 <= d6 {
                return (c, [0.0, 0.0, 1.0], TriFeature::Vertex(2));
            }

            let vb = d5 * d2 - d1 * d6;
            if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
                let denom = d2 - d6;
                let w = if denom.abs() > $seg_eps { d2 / denom } else { 0.0 };
                return (a + ac * w, [1.0 - w, 0.0, w], TriFeature::Edge(2));
            }

            let va = d3 * d6 - d5 * d4;
            if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
                let denom = (d4 - d3) + (d5 - d6);
                let w = if denom.abs() > $seg_eps {
                    (d4 - d3) / denom
                } else {
                    0.0
                };
                return (
                    b + (c - b) * w,
                    [0.0, 1.0 - w, w],
                    TriFeature::Edge(1),
                );
            }

            let denom = va + vb + vc;
            if denom.abs() <= $tri_denom_eps {
                return (a, [1.0, 0.0, 0.0], TriFeature::Vertex(0));
            }
            let inv = 1.0 / denom;
            let v = vb * inv;
            let w = vc * inv;
            let u = 1.0 - v - w;
            (a + ab * v + ac * w, [u, v, w], TriFeature::Face)
        }

        /// Closest points between segment `p1..q1` and `p2..q2`. Returns `(s, t, c1, c2)`.
        pub fn $fn_cp_seg_seg(
            p1: $vec3,
            q1: $vec3,
            p2: $vec3,
            q2: $vec3,
        ) -> ($scalar, $scalar, $vec3, $vec3) {
            let d1 = q1 - p1;
            let d2 = q2 - p2;
            let r = p1 - p2;
            let a = d1.dot(d1);
            let e = d2.dot(d2);
            let f = d2.dot(r);

            let (s, t) = if a <= $seg_eps && e <= $seg_eps {
                (0.0, 0.0)
            } else if a <= $seg_eps {
                (0.0, (f / e).clamp(0.0, 1.0))
            } else {
                let c = d1.dot(r);
                if e <= $seg_eps {
                    ((-c / a).clamp(0.0, 1.0), 0.0)
                } else {
                    let b = d1.dot(d2);
                    let denom = a * e - b * b;
                    let mut s_val = if denom.abs() > $seg_eps {
                        ((b * f - c * e) / denom).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let mut t_val = (b * s_val + f) / e;
                    if t_val < 0.0 {
                        t_val = 0.0;
                        s_val = (-c / a).clamp(0.0, 1.0);
                    } else if t_val > 1.0 {
                        t_val = 1.0;
                        s_val = ((b - c) / a).clamp(0.0, 1.0);
                    }
                    (s_val, t_val)
                }
            };

            (s, t, p1 + d1 * s, p2 + d2 * t)
        }
    };
}

impl_intersect!(
    Ray, Plane, Sphere, Triangle, Aabb3, Vec3, f32, 1e-8_f32, 1e-12_f32, 1e-18_f32,
    ray_plane, ray_sphere, ray_aabb, ray_triangle,
    closest_point_on_segment, closest_point_on_triangle, closest_point_on_aabb,
    closest_point_triangle_with_feature, closest_points_segment_segment
);

impl_intersect!(
    DRay, DPlane, DSphere, DTriangle, DAabb3, DVec3, f64, 1e-12_f64, 1e-18_f64, 1e-24_f64,
    dray_plane, dray_sphere, dray_aabb, dray_triangle,
    dclosest_point_on_segment, dclosest_point_on_triangle, dclosest_point_on_aabb,
    dclosest_point_triangle_with_feature, dclosest_points_segment_segment
);

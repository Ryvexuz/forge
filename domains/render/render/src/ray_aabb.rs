//! Robust ray and line-segment vs. axis-aligned bounding box (AABB) slab intersection.
//!
//! Uses a closed-box convention: grazing an edge, corner, or face plane counts as a hit, and
//! hits are clipped to the closed parameter interval `[t_min, t_max]`. Ray directions do not need
//! to be unit length; returned `t_enter` and `t_exit` values are expressed in units of `ray.dir`
//! such that `ray.origin + ray.dir * t` lies on the box boundary (or at the clamped interval
//! endpoint when the ray starts inside the box).
//!
//! For hits whose ray origin lies outside the box (including on an entry face with `t_enter == 0`),
//! [`Hit::normal`] is the outward unit normal of the entry face. For origins inside the box
//! (`t_enter_raw < 0.0 && t_exit_raw >= 0.0`), [`Hit::normal`] is the negated outward unit normal
//! of the exit face.
//!
//! Every entry point validates its inputs and fails closed with [`RayError`] (or `None` / `false`
//! where specified) rather than panicking or propagating NaN.

use std::error::Error;
use std::fmt;

/// Three-component double-precision vector local to `ray_aabb`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct V3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl V3 {
    /// Constructs a new `V3` from its components.
    #[inline]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    /// Returns `true` if all three components are finite (neither NaN nor infinite).
    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    #[inline]
    fn has_nan(self) -> bool {
        self.x.is_nan() || self.y.is_nan() || self.z.is_nan()
    }

    #[inline]
    fn is_zero(self) -> bool {
        self.x == 0.0 && self.y == 0.0 && self.z == 0.0
    }
}

/// Closed axis-aligned bounding box `[min, max]` with `min <= max` per axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: V3,
    pub max: V3,
}

impl Aabb {
    /// Creates a validated AABB, rejecting non-finite corners and inverted bounds (`min > max`).
    pub fn new(min: V3, max: V3) -> Result<Self, RayError> {
        let aabb = Self { min, max };
        aabb.validate()?;
        Ok(aabb)
    }

    /// Builds the tightest enclosing AABB for `points`.
    ///
    /// Returns `None` if `points` is empty or contains any non-finite component.
    pub fn from_points(points: &[V3]) -> Option<Self> {
        let first = *points.first()?;
        if !first.is_finite() {
            return None;
        }
        let mut min = first;
        let mut max = first;
        for &p in &points[1..] {
            if !p.is_finite() {
                return None;
            }
            min = V3 {
                x: min.x.min(p.x),
                y: min.y.min(p.y),
                z: min.z.min(p.z),
            };
            max = V3 {
                x: max.x.max(p.x),
                y: max.y.max(p.y),
                z: max.z.max(p.z),
            };
        }
        Some(Self { min, max })
    }

    /// Returns `true` if `p` lies inside or on the boundary of this closed box.
    ///
    /// Returns `false` if the box is invalid or `p` is non-finite.
    #[inline]
    pub fn contains(&self, p: V3) -> bool {
        self.validate().is_ok()
            && p.is_finite()
            && p.x >= self.min.x
            && p.x <= self.max.x
            && p.y >= self.min.y
            && p.y <= self.max.y
            && p.z >= self.min.z
            && p.z <= self.max.z
    }

    /// Returns the surface area of the box: `2 * (dx*dy + dy*dz + dz*dx)`.
    ///
    /// For a degenerate flat box with one zero extent, this equals twice the area of the remaining
    /// face. Returns `0.0` if the box is invalid.
    #[inline]
    pub fn surface_area(&self) -> f64 {
        if self.validate().is_err() {
            return 0.0;
        }
        let dx = self.max.x - self.min.x;
        let dy = self.max.y - self.min.y;
        let dz = self.max.z - self.min.z;
        2.0 * (dx * dy + dy * dz + dz * dx)
    }

    /// Returns the smallest AABB enclosing both `self` and `other`.
    #[inline]
    pub fn union(&self, other: Self) -> Self {
        Self {
            min: V3 {
                x: self.min.x.min(other.min.x),
                y: self.min.y.min(other.min.y),
                z: self.min.z.min(other.min.z),
            },
            max: V3 {
                x: self.max.x.max(other.max.x),
                y: self.max.y.max(other.max.y),
                z: self.max.z.max(other.max.z),
            },
        }
    }

    #[inline]
    fn validate(&self) -> Result<(), RayError> {
        if !self.min.is_finite() || !self.max.is_finite() {
            return Err(RayError::NonFinite);
        }
        if self.min.x > self.max.x || self.min.y > self.max.y || self.min.z > self.max.z {
            return Err(RayError::InvertedBox);
        }
        Ok(())
    }
}

/// Parametric ray `origin + t * dir` with precomputed reciprocal direction `inv_dir = 1.0 / dir`.
///
/// Zero direction components are allowed as long as at least one component is non-zero; their
/// corresponding `inv_dir` entries are `±inf`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray {
    pub origin: V3,
    pub dir: V3,
    pub inv_dir: V3,
}

impl Ray {
    /// Creates a validated ray and precomputes `inv_dir = 1.0 / dir` per axis.
    ///
    /// Rejects non-finite `origin` or `dir` with [`RayError::NonFinite`] and an all-zero
    /// direction with [`RayError::ZeroDirection`]. Normalization is not required.
    pub fn new(origin: V3, dir: V3) -> Result<Self, RayError> {
        if !origin.is_finite() || !dir.is_finite() {
            return Err(RayError::NonFinite);
        }
        if dir.is_zero() {
            return Err(RayError::ZeroDirection);
        }
        Ok(Self {
            origin,
            dir,
            inv_dir: V3 {
                x: 1.0 / dir.x,
                y: 1.0 / dir.y,
                z: 1.0 / dir.z,
            },
        })
    }

    #[inline]
    fn validate(&self) -> Result<(), RayError> {
        if !self.origin.is_finite() || !self.dir.is_finite() || self.inv_dir.has_nan() {
            return Err(RayError::NonFinite);
        }
        if self.dir.is_zero() {
            return Err(RayError::ZeroDirection);
        }
        Ok(())
    }
}

/// Result of a ray-AABB slab intersection clipped to `[t_min, t_max]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    /// Clipped entry parameter along the ray (`t_min <= t_enter <= t_exit`).
    pub t_enter: f64,
    /// Clipped exit parameter along the ray (`t_enter <= t_exit <= t_max`).
    pub t_exit: f64,
    /// Outward unit normal of the entry face, or the negated outward unit normal of the exit
    /// face when the ray origin lies inside the box.
    pub normal: V3,
}

/// Validation errors returned by `ray_aabb` constructors and intersection tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RayError {
    /// A ray origin, ray direction, segment endpoint, box bound, or precomputed inverse contained
    /// NaN or an unexpected infinity.
    NonFinite,
    /// A ray direction vector had all three components equal to zero.
    ZeroDirection,
    /// An axis-aligned bounding box had `min > max` on at least one axis.
    InvertedBox,
    /// An intersection interval `[t_min, t_max]` contained NaN or satisfied `t_min > t_max`.
    InvalidInterval,
}

impl fmt::Display for RayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::NonFinite => "non-finite value in ray, segment, or bounding box",
            Self::ZeroDirection => "ray direction must be non-zero",
            Self::InvertedBox => "bounding box min exceeds max on at least one axis",
            Self::InvalidInterval => "invalid intersection interval (NaN or t_min > t_max)",
        };
        f.write_str(msg)
    }
}

impl Error for RayError {}

/// Computes the slab parameter interval `(t_near, t_far)` and entry face normal sign for one axis.
///
/// Uses branchless selection semantics so that:
/// - Parallel rays (`d == 0.0`) inside or on the closed slab `[min_b, max_b]` yield
///   `(-inf, +inf)` without NaN contamination from `0.0 * ±inf`.
/// - Parallel rays strictly outside `[min_b, max_b]` yield `(+inf, -inf)`, guaranteeing a miss
///   even when the caller passes an unbounded `[t_min, t_max]` interval.
/// - Non-zero directions with `o == min_b` or `o == max_b` produce exact `0.0` even for tiny
///   subnormal directions whose reciprocal overflows to `±inf`.
#[inline]
fn slab_axis(o: f64, d: f64, inv: f64, min_b: f64, max_b: f64) -> (f64, f64, f64) {
    let t1 = if min_b == o { 0.0 } else { (min_b - o) * inv };
    let t2 = if max_b == o { 0.0 } else { (max_b - o) * inv };

    let is_parallel = d == 0.0;
    let in_slab = o >= min_b && o <= max_b;
    let parallel_near = if in_slab {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    };
    let parallel_far = if in_slab {
        f64::INFINITY
    } else {
        f64::NEG_INFINITY
    };

    // Rust's f64::min / f64::max are NaN-safe (IEEE 754-2008 minNum/maxNum).
    let t_near_d = t1.min(t2);
    let t_far_d = t1.max(t2);

    let t_near = if is_parallel { parallel_near } else { t_near_d };
    let t_far = if is_parallel { parallel_far } else { t_far_d };
    // Entry face sign is -1 for positive dir (enters min face) and +1 for negative dir (enters
    // max face). Negating the exit face normal yields the exact same sign on the exit axis.
    let entry_sign = if d > 0.0 { -1.0 } else { 1.0 };

    (t_near, t_far, entry_sign)
}

/// Tests a ray against a closed AABB within `[t_min, t_max]` using the slab method.
///
/// Grazing hits on faces, edges, or corners count as intersections. Degenerate flat boxes
/// (`min == max` on one or more axes) are supported.
///
/// When the ray origin lies outside the box, `Hit::normal` is the outward unit normal of the
/// entry face. When the ray origin lies inside the box (`t_enter_raw < 0.0 && t_exit_raw >= 0.0`),
/// `Hit::t_enter` is clamped to `t_min` (when `t_enter_raw < t_min`) and `Hit::normal` is the
/// negated outward unit normal of the exit face.
///
/// Tie-breaking when multiple axes share an exact entry or exit parameter is deterministic: X,
/// then Y, then Z.
pub fn intersect(ray: Ray, aabb: Aabb, t_min: f64, t_max: f64) -> Result<Option<Hit>, RayError> {
    ray.validate()?;
    aabb.validate()?;
    if t_min.is_nan() || t_max.is_nan() || t_min > t_max {
        return Err(RayError::InvalidInterval);
    }

    let slabs = [
        (
            slab_axis(
                ray.origin.x,
                ray.dir.x,
                ray.inv_dir.x,
                aabb.min.x,
                aabb.max.x,
            ),
            ray.dir.x != 0.0,
            0usize,
        ),
        (
            slab_axis(
                ray.origin.y,
                ray.dir.y,
                ray.inv_dir.y,
                aabb.min.y,
                aabb.max.y,
            ),
            ray.dir.y != 0.0,
            1usize,
        ),
        (
            slab_axis(
                ray.origin.z,
                ray.dir.z,
                ray.inv_dir.z,
                aabb.min.z,
                aabb.max.z,
            ),
            ray.dir.z != 0.0,
            2usize,
        ),
    ];

    let mut t_enter_raw = f64::NEG_INFINITY;
    let mut t_exit_raw = f64::INFINITY;
    let mut enter_normal = V3::new(0.0, 0.0, 0.0);
    let mut neg_exit_normal = V3::new(0.0, 0.0, 0.0);
    let mut fallback_normal = V3::new(0.0, 0.0, 0.0);
    let mut has_fallback = false;

    for ((t_near, t_far, sign), non_parallel, axis) in slabs {
        let axis_normal = match axis {
            0 => V3::new(sign, 0.0, 0.0),
            1 => V3::new(0.0, sign, 0.0),
            _ => V3::new(0.0, 0.0, sign),
        };
        if non_parallel && !has_fallback {
            fallback_normal = axis_normal;
            has_fallback = true;
        }
        if t_near > t_enter_raw {
            t_enter_raw = t_near;
            enter_normal = axis_normal;
        }
        if t_far < t_exit_raw {
            t_exit_raw = t_far;
            neg_exit_normal = axis_normal;
        }
    }

    let t_enter = t_enter_raw.max(t_min);
    let t_exit = t_exit_raw.min(t_max);
    if t_enter > t_exit {
        return Ok(None);
    }

    let origin_inside = t_enter_raw < 0.0 && t_exit_raw >= 0.0;
    let mut normal = if origin_inside {
        neg_exit_normal
    } else {
        enter_normal
    };
    if normal.is_zero() {
        normal = fallback_normal;
    }

    Ok(Some(Hit {
        t_enter,
        t_exit,
        normal,
    }))
}

/// Returns `true` if the closed line segment from `a` to `b` intersects the closed box `aabb`.
///
/// For a zero-length segment (`a == b`), returns `Ok(aabb.contains(a))`. Fails closed with
/// [`RayError::NonFinite`] if either endpoint, `b - a`, or a box bound is non-finite, and with
/// [`RayError::InvertedBox`] if `aabb` is inverted.
pub fn segment_intersects(a: V3, b: V3, aabb: Aabb) -> Result<bool, RayError> {
    if !a.is_finite() || !b.is_finite() {
        return Err(RayError::NonFinite);
    }
    aabb.validate()?;

    let dir = V3::new(b.x - a.x, b.y - a.y, b.z - a.z);
    if !dir.is_finite() {
        return Err(RayError::NonFinite);
    }
    if dir.is_zero() {
        return Ok(aabb.contains(a));
    }

    let ray = Ray::new(a, dir)?;
    Ok(intersect(ray, aabb, 0.0, 1.0)?.is_some())
}

//! Ray queries against primitive shapes.
//!
//! All casts share the same conventions:
//!
//! * A [`Ray`] has a finite origin and a unit-length direction, so the hit
//!   parameter `t` is a world-space distance along the ray.
//! * `max_t` must be finite and strictly positive; hits with `t > max_t` are
//!   rejected.
//! * Shapes are closed solids. A ray whose origin lies inside a shape (or on
//!   its boundary while not entering it) reports `t = 0` at the origin with the
//!   reverse-direction normal `-dir`. A ray starting exactly on the boundary and
//!   heading inward reports `t = 0` with the outward surface normal.
//! * Returned normals have unit length and point outward from the shape.
//!
//! Planes follow the crate-wide half-space convention used by
//! [`crate::body::Shape::Plane`]: the solid is `{ x : normal · x <= offset }`.

use foundation::vec::DVec3;

use crate::{Aabb, PhysicsError, Transform, Vec3};

/// Allowed deviation of `|dir|` from 1 for a user-constructed [`Ray`].
const UNIT_DIR_TOLERANCE: f64 = 1e-9;

/// Ray with a finite origin and unit-length direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray {
    pub origin: Vec3,
    pub dir: Vec3,
}

impl Ray {
    /// Builds a ray, normalizing `dir`.
    ///
    /// Non-finite components map to [`PhysicsError::NonFinite`]; a zero
    /// direction maps to [`PhysicsError::InvalidBody`].
    pub fn new(origin: Vec3, dir: Vec3) -> Result<Self, PhysicsError> {
        if !origin.is_finite() {
            return Err(PhysicsError::NonFinite {
                context: "ray.origin".to_string(),
            });
        }
        if !dir.is_finite() {
            return Err(PhysicsError::NonFinite {
                context: "ray.dir".to_string(),
            });
        }
        if dir.max_abs_component() == 0.0 {
            return Err(PhysicsError::InvalidBody {
                detail: "ray direction must be nonzero".to_string(),
            });
        }
        // Scaled normalization avoids overflow for huge and underflow for tiny
        // (but nonzero) directions.
        let unit = DVec3::from(dir)
            .try_normalize_scaled()
            .map(Vec3::from)
            .filter(|d| d.is_finite())
            .ok_or_else(|| PhysicsError::InvalidBody {
                detail: "ray direction cannot be normalized".to_string(),
            })?;
        Ok(Self { origin, dir: unit })
    }

    /// Point at parameter `t` along the ray.
    #[inline]
    pub fn at(&self, t: f64) -> Vec3 {
        self.origin + self.dir * t
    }
}

/// Result of a successful ray cast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RayHit {
    /// Distance along the ray, in `[0, max_t]`.
    pub t: f64,
    /// World-space hit point (`origin + t * dir`).
    pub point: Vec3,
    /// Unit outward surface normal, or `-dir` when the ray starts inside.
    pub normal: Vec3,
}

/// Shape variants accepted by [`cast_nearest`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum QueryShape {
    Aabb(Aabb),
    Sphere { center: Vec3, radius: f64 },
    Obb { xf: Transform, half_extents: Vec3 },
}

fn validate_ray(ray: &Ray) -> Result<(), PhysicsError> {
    if !ray.origin.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: "ray.origin".to_string(),
        });
    }
    if !ray.dir.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: "ray.dir".to_string(),
        });
    }
    let n = ray.dir.norm();
    if (n - 1.0).abs() > UNIT_DIR_TOLERANCE {
        return Err(PhysicsError::InvalidBody {
            detail: format!("ray direction must be unit length (|dir| = {n:e}); use Ray::new"),
        });
    }
    Ok(())
}

fn validate_max_t(max_t: f64) -> Result<(), PhysicsError> {
    if !max_t.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: "max_t".to_string(),
        });
    }
    if max_t <= 0.0 {
        return Err(PhysicsError::InvalidBody {
            detail: format!("max_t must be > 0 (got {max_t:e})"),
        });
    }
    Ok(())
}

fn validate_vec3(v: Vec3, context: &str) -> Result<(), PhysicsError> {
    if v.is_finite() {
        Ok(())
    } else {
        Err(PhysicsError::NonFinite {
            context: context.to_string(),
        })
    }
}

fn validate_aabb(aabb: &Aabb) -> Result<(), PhysicsError> {
    validate_vec3(aabb.min, "aabb.min")?;
    validate_vec3(aabb.max, "aabb.max")?;
    if !aabb.is_valid() {
        return Err(PhysicsError::InvalidBody {
            detail: "aabb min must be <= max on every axis".to_string(),
        });
    }
    Ok(())
}

fn validate_half_extents(half_extents: Vec3) -> Result<(), PhysicsError> {
    validate_vec3(half_extents, "obb.half_extents")?;
    if half_extents.x < 0.0 || half_extents.y < 0.0 || half_extents.z < 0.0 {
        return Err(PhysicsError::InvalidBody {
            detail: "obb half extents must be >= 0".to_string(),
        });
    }
    Ok(())
}

fn inside_hit(ray: &Ray) -> RayHit {
    RayHit {
        t: 0.0,
        point: ray.origin,
        normal: -ray.dir,
    }
}

fn axis_normal(axis: usize, sign: f64) -> Vec3 {
    let mut n = Vec3::ZERO;
    n[axis] = sign;
    n
}

/// Slab test on already-validated inputs. `origin`/`dir` are in the box's frame.
/// Returns `(t, normal)` where `normal` is `None` when the origin is inside.
fn slab(origin: Vec3, dir: Vec3, min: Vec3, max: Vec3, max_t: f64) -> Option<(f64, Option<Vec3>)> {
    let mut t_enter = f64::NEG_INFINITY;
    let mut t_exit = f64::INFINITY;
    let mut enter_normal: Option<Vec3> = None;

    for axis in 0..3 {
        let o = origin[axis];
        let d = dir[axis];
        let (lo, hi) = (min[axis], max[axis]);
        if d == 0.0 {
            // Parallel to this slab: either always inside it or never.
            if o < lo || o > hi {
                return None;
            }
            continue;
        }
        // Division (not multiplication by 1/d) keeps `0 / tiny == 0` instead
        // of `0 * inf == NaN`.
        let t_lo = (lo - o) / d;
        let t_hi = (hi - o) / d;
        if t_lo.is_nan() || t_hi.is_nan() {
            // Every comparison against NaN is false, which would otherwise
            // skip this axis and can report a bogus inside hit.
            return None;
        }
        let (t_near, t_far, near_sign) = if t_lo <= t_hi {
            (t_lo, t_hi, -1.0)
        } else {
            (t_hi, t_lo, 1.0)
        };
        if t_near > t_enter {
            t_enter = t_near;
            enter_normal = Some(axis_normal(axis, near_sign));
        }
        if t_far < t_exit {
            t_exit = t_far;
        }
        if t_enter > t_exit {
            return None;
        }
    }

    if t_exit < 0.0 {
        // Box lies entirely behind the origin.
        return None;
    }
    if t_enter < 0.0 || enter_normal.is_none() {
        // Origin inside the closed box (or every axis parallel and inside).
        return Some((0.0, None));
    }
    if t_enter > max_t {
        return None;
    }
    Some((t_enter, enter_normal))
}

fn ray_aabb_checked(ray: &Ray, aabb: &Aabb, max_t: f64) -> Result<Option<RayHit>, PhysicsError> {
    validate_ray(ray)?;
    validate_max_t(max_t)?;
    validate_aabb(aabb)?;
    Ok(
        slab(ray.origin, ray.dir, aabb.min, aabb.max, max_t).map(|(t, normal)| match normal {
            None => inside_hit(ray),
            Some(normal) => RayHit {
                t,
                point: ray.at(t),
                normal,
            },
        }),
    )
}

/// Casts `ray` against an axis-aligned box using the slab method.
///
/// Returns `None` on a miss and also when the inputs are invalid (non-unit or
/// non-finite ray, non-finite or inverted box, or `max_t` not finite and > 0).
/// Zero direction components are handled without producing NaN.
pub fn ray_aabb(ray: &Ray, aabb: &Aabb, max_t: f64) -> Option<RayHit> {
    ray_aabb_checked(ray, aabb, max_t).ok().flatten()
}

/// Casts `ray` against a sphere. `radius` must be finite and > 0.
pub fn ray_sphere(
    ray: &Ray,
    center: Vec3,
    radius: f64,
    max_t: f64,
) -> Result<Option<RayHit>, PhysicsError> {
    validate_ray(ray)?;
    validate_max_t(max_t)?;
    validate_vec3(center, "sphere.center")?;
    if !radius.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: "sphere.radius".to_string(),
        });
    }
    if radius <= 0.0 {
        return Err(PhysicsError::InvalidBody {
            detail: format!("sphere radius must be > 0 (got {radius:e})"),
        });
    }

    // Solve in coordinates scaled by a power of two so `origin - center`,
    // `|m|^2`, `r^2` and `b^2` cannot overflow to `inf` (and `inf - inf` to
    // NaN) for large but finite inputs. Power-of-two scaling is exact, so
    // results are bitwise unchanged whenever the unscaled form does not
    // overflow or underflow.
    let scale = pow2_floor(
        ray.origin
            .max_abs_component()
            .max(center.max_abs_component())
            .max(radius),
    );
    let m = ray.origin / scale - center / scale;
    let rs = radius / scale;
    let b = m.dot(ray.dir);
    let c = m.norm_sq() - rs * rs;
    if c < 0.0 || (c == 0.0 && b >= 0.0) {
        // Inside, or on the surface without entering.
        return Ok(Some(inside_hit(ray)));
    }
    if b > 0.0 {
        // Outside and pointing away.
        return Ok(None);
    }
    // `r^2 - |perp|^2` (perpendicular distance from the center to the line)
    // avoids the catastrophic cancellation of `b^2 - c` for distant rays.
    let perp = m - ray.dir * b;
    let disc = rs * rs - perp.norm_sq();
    if disc.is_nan() || disc < 0.0 {
        return Ok(None);
    }
    let ts = (-b - disc.sqrt()).max(0.0);
    let t = ts * scale;
    if !t.is_finite() || t > max_t {
        return Ok(None);
    }
    let point = ray.at(t);
    let normal = (m + ray.dir * ts).try_normalized(0.0).unwrap_or(-ray.dir);
    Ok(Some(RayHit { t, point, normal }))
}

/// Largest power of two `<= x` for finite `x > 0` (clamped to the smallest
/// normal power for subnormal `x`). Dividing by it is exact and maps `x`
/// into `[1, 2)` (or below 1 for subnormals).
fn pow2_floor(x: f64) -> f64 {
    debug_assert!(x.is_finite() && x > 0.0);
    let exp_bits = x.to_bits() & 0x7ff0_0000_0000_0000;
    if exp_bits == 0 {
        f64::MIN_POSITIVE
    } else {
        f64::from_bits(exp_bits)
    }
}

/// Casts `ray` against the half-space `{ x : normal · x <= offset }`.
///
/// The boundary is `normal · x = offset` exactly as given; `normal` need not be
/// unit length (both sides are rescaled internally) but must be nonzero. The
/// reported hit normal is the unit outward `normal`.
pub fn ray_plane(
    ray: &Ray,
    normal: Vec3,
    offset: f64,
    max_t: f64,
) -> Result<Option<RayHit>, PhysicsError> {
    validate_ray(ray)?;
    validate_max_t(max_t)?;
    validate_vec3(normal, "plane.normal")?;
    if !offset.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: "plane.offset".to_string(),
        });
    }
    let len = normal.norm();
    if len == 0.0 || !len.is_finite() {
        return Err(PhysicsError::InvalidBody {
            detail: "plane normal must have nonzero finite norm".to_string(),
        });
    }
    let n = normal / len;
    let off = offset / len;

    let s = n.dot(ray.origin) - off;
    let denom = n.dot(ray.dir);
    if s < 0.0 || (s == 0.0 && denom >= 0.0) {
        // Inside the half-space, or on the boundary without entering.
        return Ok(Some(inside_hit(ray)));
    }
    if denom >= 0.0 {
        // Parallel above the plane, or pointing away (plane behind the ray).
        return Ok(None);
    }
    let t = -s / denom;
    if t > max_t {
        return Ok(None);
    }
    Ok(Some(RayHit {
        t,
        point: ray.at(t),
        normal: n,
    }))
}

/// Casts `ray` against an oriented box with local half extents `half_extents`
/// placed at `xf`. The ray is moved into box space with `inv_rotate_vec3` and
/// the hit normal is rotated back to world space.
pub fn ray_obb(
    ray: &Ray,
    xf: &Transform,
    half_extents: Vec3,
    max_t: f64,
) -> Result<Option<RayHit>, PhysicsError> {
    validate_ray(ray)?;
    validate_max_t(max_t)?;
    validate_vec3(xf.position, "obb.position")?;
    let q = xf.orientation.try_normalized("obb.orientation")?;
    validate_half_extents(half_extents)?;

    // Large finite inputs can overflow `origin - position` to `inf`, and the
    // quaternion rotation then yields NaN (`0 * inf`, `inf - inf`). Fail
    // closed rather than let `slab` read NaN as an inside hit.
    let offset = ray.origin - xf.position;
    validate_vec3(offset, "obb.local_origin")?;
    let local_origin = q.inv_rotate_vec3(offset);
    validate_vec3(local_origin, "obb.local_origin")?;
    let local_dir = q.inv_rotate_vec3(ray.dir);
    validate_vec3(local_dir, "obb.local_dir")?;
    let hit = slab(local_origin, local_dir, -half_extents, half_extents, max_t);
    Ok(hit.map(|(t, local_normal)| match local_normal {
        None => inside_hit(ray),
        Some(ln) => RayHit {
            t,
            point: ray.at(t),
            normal: q.rotate_vec3(ln).try_normalized(0.0).unwrap_or(-ray.dir),
        },
    }))
}

/// Casts `ray` against every shape and returns the nearest hit with its id.
///
/// Equal `t` values are broken by the lowest id. Any invalid shape or
/// argument returns an error, regardless of whether it would have been hit.
pub fn cast_nearest(
    ray: &Ray,
    shapes: &[(u64, QueryShape)],
    max_t: f64,
) -> Result<Option<(u64, RayHit)>, PhysicsError> {
    validate_ray(ray)?;
    validate_max_t(max_t)?;
    let mut best: Option<(u64, RayHit)> = None;
    for (id, shape) in shapes {
        let hit = match shape {
            QueryShape::Aabb(aabb) => ray_aabb_checked(ray, aabb, max_t)?,
            QueryShape::Sphere { center, radius } => ray_sphere(ray, *center, *radius, max_t)?,
            QueryShape::Obb { xf, half_extents } => ray_obb(ray, xf, *half_extents, max_t)?,
        };
        if let Some(hit) = hit {
            let better = match &best {
                None => true,
                Some((best_id, best_hit)) => {
                    hit.t < best_hit.t || (hit.t == best_hit.t && *id < *best_id)
                }
            };
            if better {
                best = Some((*id, hit));
            }
        }
    }
    Ok(best)
}

//! Convex polyhedron plane slicing with cap faces.
//!
//! [`slice`] cuts a closed, outward-wound convex polyhedron ([`ConvexPoly`]) by a [`Plane`] into
//! the part above the plane (`n·p > offset`) and the part below it (`n·p < offset`). Every face is
//! clipped against the plane with Sutherland-Hodgman, and the hole left by the cut is closed by a
//! cap polygon. The cap vertices are ordered by angle around their centroid in an orthonormal
//! basis of the plane and emitted with opposite windings on the two halves, so both outputs are
//! closed and wind outward.
//!
//! # Robustness model
//!
//! * Inputs are validated fail-closed: non-finite coordinates, offsets or tolerances, zero
//!   normals, out-of-range face indices, too few vertices or faces and non-positive volumes are
//!   reported as a [`SliceError`]. Nothing in this module panics on bad input.
//! * Vertices within `eps` of the plane are snapped onto it and count as lying on the plane, so a
//!   plane that only touches a vertex, an edge or a whole face never produces a sliver: the
//!   untouched side is `None` and the other side is a clone of the input.
//! * An edge crossing the plane is intersected once, in a canonical (lower index first) order, so
//!   the two faces sharing the edge reference the same new vertex. Cap vertices closer than `eps`
//!   are merged.
//! * No hashing and no transcendental functions are used: the cap is sorted with a rational
//!   pseudo-angle and the output vertex order follows the input order, so results are bitwise
//!   reproducible across platforms.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::{Add, Mul, Neg, Sub};

/// Halves whose volume is at most this fraction of the input volume are treated as slivers and
/// dropped.
pub const SLIVER_VOLUME_FRACTION: f64 = 1e-12;

/// A 3D vector or point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vec3 {
    /// X component.
    pub x: f64,
    /// Y component.
    pub y: f64,
    /// Z component.
    pub z: f64,
}

impl Vec3 {
    /// Creates a vector from its components.
    #[must_use]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    /// The zero vector.
    #[must_use]
    pub const fn zero() -> Self {
        Self::new(0.0, 0.0, 0.0)
    }

    /// Dot product.
    #[must_use]
    pub fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    /// Cross product.
    #[must_use]
    pub fn cross(self, other: Self) -> Self {
        Self::new(
            self.y * other.z - self.z * other.y,
            self.z * other.x - self.x * other.z,
            self.x * other.y - self.y * other.x,
        )
    }

    /// Euclidean length.
    #[must_use]
    pub fn length(self) -> f64 {
        self.dot(self).sqrt()
    }

    /// Whether all components are finite.
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

impl Add for Vec3 {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }
}

impl Sub for Vec3 {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }
}

impl Mul<f64> for Vec3 {
    type Output = Self;
    fn mul(self, rhs: f64) -> Self {
        Self::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }
}

impl Neg for Vec3 {
    type Output = Self;
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
    }
}

/// Errors reported by plane and polyhedron construction and by [`slice`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SliceError {
    /// A coordinate, offset, tolerance or derived quantity is NaN or infinite.
    NonFinite,
    /// The plane normal has zero (or subnormal) length.
    ZeroNormal,
    /// The input is geometrically degenerate (non-positive tolerance, flat or inverted
    /// polyhedron, face with fewer than three indices, fewer than four faces).
    Degenerate,
    /// The polyhedron has fewer than four vertices.
    TooFewVertices,
    /// A face references a vertex index that does not exist.
    InvalidFaceIndex,
}

impl fmt::Display for SliceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::NonFinite => "non-finite value",
            Self::ZeroNormal => "plane normal has zero length",
            Self::Degenerate => "degenerate input",
            Self::TooFewVertices => "polyhedron needs at least four vertices",
            Self::InvalidFaceIndex => "face references a missing vertex",
        };
        f.write_str(text)
    }
}

impl std::error::Error for SliceError {}

/// The plane `normal · p = offset` with a unit normal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plane {
    /// Unit normal. "Above" is the side the normal points to.
    pub normal: Vec3,
    /// Signed distance of the plane from the origin along `normal`.
    pub offset: f64,
}

impl Plane {
    /// Creates the plane `normal · p = offset`.
    ///
    /// The normal is normalised and the offset divided by the same length, so the described
    /// point set is unchanged: `Plane::new((0, 0, 2), 1)` is the plane `z = 0.5`.
    ///
    /// # Errors
    ///
    /// [`SliceError::NonFinite`] for a non-finite component or offset (or an overflowing
    /// length), [`SliceError::ZeroNormal`] for a zero or subnormal-length normal.
    pub fn new(normal: Vec3, offset: f64) -> Result<Self, SliceError> {
        if !normal.is_finite() || !offset.is_finite() {
            return Err(SliceError::NonFinite);
        }
        // Scale first so the squared length cannot overflow or underflow.
        let scale = normal.x.abs().max(normal.y.abs()).max(normal.z.abs());
        if scale < f64::MIN_POSITIVE {
            return Err(SliceError::ZeroNormal);
        }
        let scaled = normal * (1.0 / scale);
        let length = scaled.length();
        let unit = scaled * (1.0 / length);
        let offset = offset / scale / length;
        if !unit.is_finite() || !offset.is_finite() {
            return Err(SliceError::NonFinite);
        }
        Ok(Self {
            normal: unit,
            offset,
        })
    }

    /// Signed distance of `point` from the plane (positive above).
    #[must_use]
    pub fn signed_distance(&self, point: Vec3) -> f64 {
        self.normal.dot(point) - self.offset
    }

    fn validate(&self) -> Result<(), SliceError> {
        if !self.normal.is_finite() || !self.offset.is_finite() {
            return Err(SliceError::NonFinite);
        }
        let length = self.normal.length();
        if length < f64::MIN_POSITIVE {
            return Err(SliceError::ZeroNormal);
        }
        if (length - 1.0).abs() > 1e-9 {
            return Err(SliceError::Degenerate);
        }
        Ok(())
    }
}

/// A closed convex polyhedron with counter-clockwise (seen from outside) faces.
#[derive(Clone, Debug, PartialEq)]
pub struct ConvexPoly {
    /// Vertex positions.
    pub vertices: Vec<Vec3>,
    /// Faces as vertex index loops, counter-clockwise when seen from outside.
    pub faces: Vec<Vec<usize>>,
}

impl ConvexPoly {
    /// Creates a polyhedron after validating it.
    ///
    /// # Errors
    ///
    /// [`SliceError::NonFinite`] for a non-finite coordinate, [`SliceError::TooFewVertices`] for
    /// fewer than four vertices, [`SliceError::Degenerate`] for fewer than four faces or a face
    /// with fewer than three indices, [`SliceError::InvalidFaceIndex`] for an out-of-range index.
    pub fn new(vertices: Vec<Vec3>, faces: Vec<Vec<usize>>) -> Result<Self, SliceError> {
        let poly = Self { vertices, faces };
        poly.validate()?;
        Ok(poly)
    }

    fn validate(&self) -> Result<(), SliceError> {
        if self.vertices.iter().any(|v| !v.is_finite()) {
            return Err(SliceError::NonFinite);
        }
        if self.vertices.len() < 4 {
            return Err(SliceError::TooFewVertices);
        }
        if self.faces.len() < 4 {
            return Err(SliceError::Degenerate);
        }
        for face in &self.faces {
            if face.iter().any(|&i| i >= self.vertices.len()) {
                return Err(SliceError::InvalidFaceIndex);
            }
            if face.len() < 3 {
                return Err(SliceError::Degenerate);
            }
        }
        Ok(())
    }

    /// Reference point used to keep the volume integrals well conditioned far from the origin.
    fn reference(&self) -> Vec3 {
        self.vertices.first().copied().unwrap_or_else(Vec3::zero)
    }

    /// Signed tetrahedra `(volume, centroid offset from the reference point)` of a fan
    /// triangulation of every face against the reference point.
    fn for_each_tetra(&self, mut visit: impl FnMut(f64, Vec3)) {
        let origin = self.reference();
        for face in &self.faces {
            let Some(&first) = face.first() else { continue };
            let Some(&a) = self.vertices.get(first) else {
                continue;
            };
            let a = a - origin;
            for pair in face.windows(2).skip(1) {
                let (Some(b), Some(c)) = (self.vertices.get(pair[0]), self.vertices.get(pair[1]))
                else {
                    continue;
                };
                let b = *b - origin;
                let c = *c - origin;
                let volume = a.dot(b.cross(c)) / 6.0;
                visit(volume, (a + b + c) * 0.25);
            }
        }
    }

    /// Enclosed volume from the divergence theorem; positive for outward winding.
    #[must_use]
    pub fn volume(&self) -> f64 {
        let mut total = 0.0;
        self.for_each_tetra(|volume, _| total += volume);
        total
    }

    /// Centre of mass of the enclosed solid (uniform density). Falls back to the vertex average
    /// when the volume is zero.
    #[must_use]
    pub fn centroid(&self) -> Vec3 {
        let mut total = 0.0;
        let mut moment = Vec3::zero();
        self.for_each_tetra(|volume, centre| {
            total += volume;
            moment = moment + centre * volume;
        });
        let origin = self.reference();
        if total != 0.0 && total.is_finite() {
            return origin + moment * (1.0 / total);
        }
        if self.vertices.is_empty() {
            return Vec3::zero();
        }
        let sum = self
            .vertices
            .iter()
            .fold(Vec3::zero(), |acc, &v| acc + (v - origin));
        origin + sum * (1.0 / self.vertices.len() as f64)
    }
}

/// The two halves produced by [`slice`].
#[derive(Clone, Debug, PartialEq)]
pub struct SliceResult {
    /// The part with `n·p >= offset`, or `None` when it would be empty or a sliver.
    pub above: Option<ConvexPoly>,
    /// The part with `n·p <= offset`, or `None` when it would be empty or a sliver.
    pub below: Option<ConvexPoly>,
}

/// Which side of the plane a vertex is on after snapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Below,
    On,
    Above,
}

/// Shared vertex pool used while clipping: snapped input vertices followed by edge
/// intersections.
struct Pool {
    vertices: Vec<Vec3>,
    sides: Vec<Side>,
    distances: Vec<f64>,
    edge_points: BTreeMap<(usize, usize), usize>,
    plane: Plane,
}

impl Pool {
    fn side(&self, index: usize) -> Side {
        self.sides.get(index).copied().unwrap_or(Side::On)
    }

    /// The vertex where edge `(i, j)` crosses the plane, created once per undirected edge.
    fn intersection(&mut self, i: usize, j: usize) -> usize {
        let key = (i.min(j), i.max(j));
        if let Some(&index) = self.edge_points.get(&key) {
            return index;
        }
        let (a, b) = key;
        let pa = self.vertices.get(a).copied().unwrap_or_else(Vec3::zero);
        let pb = self.vertices.get(b).copied().unwrap_or_else(Vec3::zero);
        let da = self.distances.get(a).copied().unwrap_or(0.0);
        let db = self.distances.get(b).copied().unwrap_or(0.0);
        let t = da / (da - db);
        let point = pa + (pb - pa) * t;
        // Project exactly onto the plane so the cap is planar.
        let point = point - self.plane.normal * self.plane.signed_distance(point);
        let index = self.vertices.len();
        self.vertices.push(point);
        self.sides.push(Side::On);
        self.distances.push(0.0);
        self.edge_points.insert(key, index);
        index
    }

    /// Sutherland-Hodgman clip of one face, keeping the `keep` side and on-plane vertices.
    fn clip(&mut self, face: &[usize], keep: Side) -> Vec<usize> {
        let mut out = Vec::with_capacity(face.len() + 2);
        for (k, &i) in face.iter().enumerate() {
            let j = face[(k + 1) % face.len()];
            let si = self.side(i);
            let sj = self.side(j);
            if si == keep || si == Side::On {
                out.push(i);
            }
            let crosses = matches!(
                (si, sj),
                (Side::Above, Side::Below) | (Side::Below, Side::Above)
            );
            if crosses {
                out.push(self.intersection(i, j));
            }
        }
        out
    }
}

/// Removes consecutive (cyclic) duplicate indices.
fn dedup_cyclic(face: &mut Vec<usize>) {
    face.dedup();
    while face.len() > 1 && face.first() == face.last() {
        face.pop();
    }
}

/// Monotone pseudo-angle of `(x, y)` in `[0, 4)`, counter-clockwise from the positive x axis.
fn pseudo_angle(x: f64, y: f64) -> f64 {
    let denom = x.abs() + y.abs();
    if denom == 0.0 {
        return 0.0;
    }
    if y >= 0.0 {
        if x >= 0.0 { y / denom } else { 1.0 - x / denom }
    } else if x < 0.0 {
        2.0 - y / denom
    } else {
        3.0 + x / denom
    }
}

/// An orthonormal basis `(u, v)` of the plane with `u × v = normal`.
fn plane_basis(normal: Vec3) -> (Vec3, Vec3) {
    let axis = if normal.x.abs() <= normal.y.abs() && normal.x.abs() <= normal.z.abs() {
        Vec3::new(1.0, 0.0, 0.0)
    } else if normal.y.abs() <= normal.z.abs() {
        Vec3::new(0.0, 1.0, 0.0)
    } else {
        Vec3::new(0.0, 0.0, 1.0)
    };
    let u = normal.cross(axis);
    let u = u * (1.0 / u.length());
    let v = normal.cross(u);
    (u, v)
}

/// Builds a compact polyhedron from the faces, keeping vertices in pool order.
fn compact(pool: &[Vec3], faces: &[Vec<usize>]) -> ConvexPoly {
    let used: BTreeSet<usize> = faces.iter().flatten().copied().collect();
    let remap: BTreeMap<usize, usize> = used
        .iter()
        .enumerate()
        .map(|(new, &old)| (old, new))
        .collect();
    let vertices = used
        .iter()
        .map(|&i| pool.get(i).copied().unwrap_or_else(Vec3::zero))
        .collect();
    let faces = faces
        .iter()
        .map(|face| {
            face.iter()
                .map(|i| remap.get(i).copied().unwrap_or(0))
                .collect()
        })
        .collect();
    ConvexPoly { vertices, faces }
}

/// Cuts `poly` by `plane` into the parts above and below it, closing each part with a cap face.
///
/// Vertices within `eps` of the plane are snapped onto it. When the plane misses the polyhedron
/// (or only touches it within `eps`) the empty side is `None` and the other side is a clone of
/// `poly`. Halves of at most [`SLIVER_VOLUME_FRACTION`] of the input volume are dropped.
///
/// # Errors
///
/// [`SliceError::NonFinite`] for a non-finite `eps` or non-finite geometry,
/// [`SliceError::Degenerate`] for `eps <= 0`, a non-unit plane normal, a non-positive input
/// volume or a cut whose cap cannot be formed, and the validation errors of [`ConvexPoly::new`]
/// and [`Plane::new`] for malformed inputs.
pub fn slice(poly: &ConvexPoly, plane: &Plane, eps: f64) -> Result<SliceResult, SliceError> {
    if !eps.is_finite() {
        return Err(SliceError::NonFinite);
    }
    if eps <= 0.0 {
        return Err(SliceError::Degenerate);
    }
    poly.validate()?;
    plane.validate()?;
    let input_volume = poly.volume();
    if !input_volume.is_finite() {
        return Err(SliceError::NonFinite);
    }
    if input_volume <= 0.0 {
        return Err(SliceError::Degenerate);
    }

    let mut vertices = Vec::with_capacity(poly.vertices.len());
    let mut sides = Vec::with_capacity(poly.vertices.len());
    let mut distances = Vec::with_capacity(poly.vertices.len());
    for &v in &poly.vertices {
        let d = plane.signed_distance(v);
        if !d.is_finite() {
            return Err(SliceError::NonFinite);
        }
        if d.abs() <= eps {
            vertices.push(v - plane.normal * d);
            sides.push(Side::On);
            distances.push(0.0);
        } else {
            vertices.push(v);
            sides.push(if d > 0.0 { Side::Above } else { Side::Below });
            distances.push(d);
        }
    }
    let has_above = sides.contains(&Side::Above);
    let has_below = sides.contains(&Side::Below);
    match (has_above, has_below) {
        (false, false) => return Err(SliceError::Degenerate),
        (true, false) => return Ok(whole_above(poly)),
        (false, true) => return Ok(whole_below(poly)),
        (true, true) => {}
    }

    let mut pool = Pool {
        vertices,
        sides,
        distances,
        edge_points: BTreeMap::new(),
        plane: *plane,
    };
    let mut above_faces = Vec::new();
    let mut below_faces = Vec::new();
    for face in &poly.faces {
        for (keep, out) in [
            (Side::Above, &mut above_faces),
            (Side::Below, &mut below_faces),
        ] {
            let mut clipped = pool.clip(face, keep);
            dedup_cyclic(&mut clipped);
            let on_plane = clipped.iter().all(|&i| pool.side(i) == Side::On);
            if clipped.len() >= 3 && !on_plane {
                out.push(clipped);
            }
        }
    }

    // Cap points: every on-plane vertex referenced by the clipped faces.
    let cap_points: BTreeSet<usize> = above_faces
        .iter()
        .chain(below_faces.iter())
        .flatten()
        .copied()
        .filter(|&i| pool.side(i) == Side::On)
        .collect();
    if cap_points.len() < 3 {
        return Err(SliceError::Degenerate);
    }
    let count = cap_points.len() as f64;
    let first = cap_points
        .first()
        .and_then(|&i| pool.vertices.get(i))
        .copied()
        .unwrap_or_else(Vec3::zero);
    let centre_offset = cap_points
        .iter()
        .filter_map(|&i| pool.vertices.get(i))
        .fold(Vec3::zero(), |acc, &p| acc + (p - first))
        * (1.0 / count);
    let centre = first + centre_offset;
    let (u, v) = plane_basis(plane.normal);
    let mut ordered: Vec<(f64, usize)> = cap_points
        .iter()
        .map(|&i| {
            let rel = pool.vertices.get(i).copied().unwrap_or(centre) - centre;
            (pseudo_angle(rel.dot(u), rel.dot(v)), i)
        })
        .collect();
    ordered.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    if ordered.iter().any(|(angle, _)| !angle.is_finite()) {
        return Err(SliceError::NonFinite);
    }

    // Merge cap vertices closer than `eps` (cyclically adjacent in angular order).
    let mut merge: BTreeMap<usize, usize> = BTreeMap::new();
    let mut cap: Vec<usize> = Vec::with_capacity(ordered.len());
    let position = |i: usize| pool.vertices.get(i).copied().unwrap_or_else(Vec3::zero);
    for &(_, i) in &ordered {
        match cap.last() {
            Some(&last) if (position(i) - position(last)).length() <= eps => {
                merge.insert(i, last);
            }
            _ => cap.push(i),
        }
    }
    while cap.len() > 1 {
        let (Some(&last), Some(&head)) = (cap.last(), cap.first()) else {
            break;
        };
        if (position(last) - position(head)).length() > eps {
            break;
        }
        merge.insert(last, head);
        cap.pop();
    }
    if cap.len() < 3 {
        return Err(SliceError::Degenerate);
    }
    let resolve = |i: usize| {
        let mut current = i;
        while let Some(&next) = merge.get(&current) {
            current = next;
        }
        current
    };
    let finish = |faces: Vec<Vec<usize>>| -> Vec<Vec<usize>> {
        faces
            .into_iter()
            .filter_map(|face| {
                let mut face: Vec<usize> = face.into_iter().map(resolve).collect();
                dedup_cyclic(&mut face);
                (face.len() >= 3).then_some(face)
            })
            .collect()
    };
    let mut above_faces = finish(above_faces);
    let mut below_faces = finish(below_faces);

    // The cap is counter-clockwise about +n: outward for the lower half, reversed for the upper.
    below_faces.push(cap.clone());
    cap.reverse();
    above_faces.push(cap);

    let above = compact(&pool.vertices, &above_faces);
    let below = compact(&pool.vertices, &below_faces);
    let sliver = input_volume * SLIVER_VOLUME_FRACTION;
    let above_ok = above.volume() > sliver && above.validate().is_ok();
    let below_ok = below.volume() > sliver && below.validate().is_ok();
    Ok(match (above_ok, below_ok) {
        (true, true) => SliceResult {
            above: Some(above),
            below: Some(below),
        },
        (true, false) => whole_above(poly),
        (false, true) => whole_below(poly),
        (false, false) => return Err(SliceError::Degenerate),
    })
}

fn whole_above(poly: &ConvexPoly) -> SliceResult {
    SliceResult {
        above: Some(poly.clone()),
        below: None,
    }
}

fn whole_below(poly: &ConvexPoly) -> SliceResult {
    SliceResult {
        above: None,
        below: Some(poly.clone()),
    }
}

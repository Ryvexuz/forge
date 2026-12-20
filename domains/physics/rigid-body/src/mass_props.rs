//! Mass properties of solid bodies and their principal axes.
//!
//! [`MassProps`] stores the mass, the center of mass and the inertia tensor
//! about the center of mass, expressed in world axes. Values come from closed
//! triangle meshes ([`from_triangle_mesh`], Mirtich/Eberly polyhedral
//! integration) or analytic primitives ([`solid_box`], [`solid_sphere`],
//! [`solid_cylinder`], [`solid_capsule`]), and can be moved, rotated, combined
//! and diagonalised ([`MassProps::principal`]).
//!
//! Every entry point validates its inputs and fails closed with a
//! [`MassError`]; nothing here panics on bad input.

use std::collections::BTreeMap;
use std::fmt;

/// 3-vector as plain array.
pub type V3 = [f64; 3];
/// Row-major 3x3 matrix as plain array.
pub type M3 = [[f64; 3]; 3];

/// Mass, center of mass and inertia tensor about the center (world axes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MassProps {
    pub mass: f64,
    pub center: V3,
    pub inertia: M3,
}

/// Principal moments (ascending) and the matching axes.
///
/// `axes` holds the unit eigenvectors as *columns*: `axes[r][k]` is component
/// `r` of the axis for `moments[k]`. The frame is right-handed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Principal {
    pub moments: V3,
    pub axes: M3,
}

/// Why a mass-property computation was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MassError {
    /// No vertices, no triangles, or no bodies to combine.
    EmptyMesh,
    /// A triangle references a vertex index past the end of the vertex list.
    IndexOutOfRange,
    /// Density is zero or negative.
    NonPositiveDensity,
    /// The mesh is not a closed, consistently wound surface: some edge is not
    /// shared by exactly two triangles traversing it in opposite directions.
    NotClosed,
    /// The mesh encloses negative volume (inward-facing winding).
    NegativeVolume,
    /// An input or a result is NaN or infinite.
    NonFinite,
    /// A dimension, total mass or enclosed volume is zero (or a dimension is
    /// negative), or a matrix passed as a rotation is not a proper rotation.
    Degenerate,
}

impl fmt::Display for MassError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::EmptyMesh => "empty mesh or body list",
            Self::IndexOutOfRange => "triangle index out of range",
            Self::NonPositiveDensity => "density must be positive",
            Self::NotClosed => "mesh is not closed (edge not shared by exactly two faces)",
            Self::NegativeVolume => "mesh encloses negative volume (inward winding)",
            Self::NonFinite => "non-finite input or result",
            Self::Degenerate => "degenerate dimension, mass, volume or rotation",
        };
        f.write_str(text)
    }
}

impl std::error::Error for MassError {}

// ------------------------------------------------------------------ helpers

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn mat_mul(a: &M3, b: &M3) -> M3 {
    let mut out = [[0.0; 3]; 3];
    for (r, row) in out.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            *cell = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

fn transpose(a: &M3) -> M3 {
    let mut out = [[0.0; 3]; 3];
    for (r, row) in a.iter().enumerate() {
        for (c, &v) in row.iter().enumerate() {
            out[c][r] = v;
        }
    }
    out
}

fn mat_vec(a: &M3, v: V3) -> V3 {
    [dot(a[0], v), dot(a[1], v), dot(a[2], v)]
}

fn column(a: &M3, c: usize) -> V3 {
    [a[0][c], a[1][c], a[2][c]]
}

fn set_column(a: &mut M3, c: usize, v: V3) {
    for (row, &x) in a.iter_mut().zip(v.iter()) {
        row[c] = x;
    }
}

fn det(a: &M3) -> f64 {
    dot(a[0], cross(a[1], a[2]))
}

fn symmetrize(a: &M3) -> M3 {
    let mut out = *a;
    for r in 0..3 {
        for c in (r + 1)..3 {
            let m = 0.5 * (a[r][c] + a[c][r]);
            out[r][c] = m;
            out[c][r] = m;
        }
    }
    out
}

fn finite_v3(v: &V3) -> bool {
    v.iter().all(|x| x.is_finite())
}

fn finite_m3(m: &M3) -> bool {
    m.iter().all(finite_v3)
}

fn check_density(density: f64) -> Result<(), MassError> {
    if !density.is_finite() {
        return Err(MassError::NonFinite);
    }
    if density <= 0.0 {
        return Err(MassError::NonPositiveDensity);
    }
    Ok(())
}

fn check_dimension(d: f64) -> Result<(), MassError> {
    if !d.is_finite() {
        return Err(MassError::NonFinite);
    }
    if d <= 0.0 {
        return Err(MassError::Degenerate);
    }
    Ok(())
}

/// Final check on every computed result: it must satisfy [`validate`], so a
/// mass that underflowed to zero is [`MassError::Degenerate`], not `Ok`.
fn finish(props: MassProps) -> Result<MassProps, MassError> {
    validate(&props)?;
    Ok(props)
}

/// [`finish`] for a freshly built solid body, whose principal moments are all
/// strictly positive: a diagonal inertia entry that underflowed to zero (or
/// went negative through rounding) is [`MassError::Degenerate`].
fn finish_solid(props: MassProps) -> Result<MassProps, MassError> {
    validate(&props)?;
    if (0..3).any(|k| props.inertia[k][k] <= 0.0) {
        return Err(MassError::Degenerate);
    }
    Ok(props)
}

fn validate(props: &MassProps) -> Result<(), MassError> {
    if !(props.mass.is_finite() && finite_v3(&props.center) && finite_m3(&props.inertia)) {
        return Err(MassError::NonFinite);
    }
    if props.mass <= 0.0 {
        return Err(MassError::Degenerate);
    }
    Ok(())
}

/// Order-independent compensated sum: the terms are sorted by value first, so
/// any permutation of the input produces bit-identical output, then summed
/// with Neumaier's variant of Kahan compensation.
fn ordered_compensated_sum(terms: &mut [f64]) -> f64 {
    terms.sort_by(f64::total_cmp);
    let mut sum = 0.0_f64;
    let mut comp = 0.0_f64;
    for &x in terms.iter() {
        let t = sum + x;
        if sum.abs() >= x.abs() {
            comp += (sum - t) + x;
        } else {
            comp += (x - t) + sum;
        }
        sum = t;
    }
    sum + comp
}

/// `m * (|d|^2 E - d d^T)`: the parallel-axis term for an offset `d`.
fn parallel_axis_term(mass: f64, d: V3) -> M3 {
    let d2 = dot(d, d);
    let mut out = [[0.0; 3]; 3];
    for (r, row) in out.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            let diag = if r == c { d2 } else { 0.0 };
            *cell = mass * (diag - d[r] * d[c]);
        }
    }
    out
}

fn mat_add(a: &M3, b: &M3) -> M3 {
    let mut out = *a;
    for (row, brow) in out.iter_mut().zip(b.iter()) {
        for (cell, &x) in row.iter_mut().zip(brow.iter()) {
            *cell += x;
        }
    }
    out
}

fn diagonal(m: f64, ixx: f64, iyy: f64, izz: f64) -> MassProps {
    MassProps {
        mass: m,
        center: [0.0; 3],
        inertia: [[ixx, 0.0, 0.0], [0.0, iyy, 0.0], [0.0, 0.0, izz]],
    }
}

// ------------------------------------------------------------- triangle mesh

/// Mass properties of the solid bounded by a closed, outward-wound triangle
/// mesh of uniform `density`.
///
/// Equivalent to [`from_triangle_mesh_with`] with the closedness check on.
pub fn from_triangle_mesh(
    verts: &[V3],
    tris: &[[u32; 3]],
    density: f64,
) -> Result<MassProps, MassError> {
    from_triangle_mesh_with(verts, tris, density, true)
}

/// Mass properties of a triangle mesh (Mirtich/Eberly polyhedral integrals).
///
/// When `check_closed` is true, every edge must be shared by exactly two
/// triangles that traverse it in opposite directions (closed and consistently
/// wound), otherwise [`MassError::NotClosed`]. Triangles must be wound
/// counter-clockwise seen from outside; uniformly inward winding gives
/// [`MassError::NegativeVolume`] and zero enclosed volume gives
/// [`MassError::Degenerate`], as does a mass or principal moment that
/// underflows to zero.
///
/// Coordinates are integrated relative to the vertex bounding-box center to
/// limit cancellation, and per-triangle contributions are summed with an
/// order-independent compensated sum, so the result does not depend on the
/// order of `tris`.
pub fn from_triangle_mesh_with(
    verts: &[V3],
    tris: &[[u32; 3]],
    density: f64,
    check_closed: bool,
) -> Result<MassProps, MassError> {
    check_density(density)?;
    if verts.is_empty() || tris.is_empty() {
        return Err(MassError::EmptyMesh);
    }
    if !verts.iter().all(finite_v3) {
        return Err(MassError::NonFinite);
    }
    let n = verts.len();
    if tris.iter().any(|t| t.iter().any(|&i| i as usize >= n)) {
        return Err(MassError::IndexOutOfRange);
    }
    if check_closed && !is_closed(tris) {
        return Err(MassError::NotClosed);
    }

    // Reference point: bounding-box center of the vertices.
    let mut lo = verts[0];
    let mut hi = verts[0];
    for v in verts {
        for k in 0..3 {
            lo[k] = lo[k].min(v[k]);
            hi[k] = hi[k].max(v[k]);
        }
    }
    let origin = scale(add(lo, hi), 0.5);
    let extent = (0..3).map(|k| hi[k] - lo[k]).fold(0.0_f64, f64::max);
    if !(origin.iter().all(|x| x.is_finite()) && extent.is_finite()) {
        return Err(MassError::NonFinite);
    }

    // Integrals of 1, x, y, z, x^2, y^2, z^2, xy, yz, zx (unscaled).
    let mut terms: [Vec<f64>; 10] = std::array::from_fn(|_| Vec::with_capacity(tris.len()));
    for t in tris {
        let p0 = sub(verts[t[0] as usize], origin);
        let p1 = sub(verts[t[1] as usize], origin);
        let p2 = sub(verts[t[2] as usize], origin);
        let d = cross(sub(p1, p0), sub(p2, p0));
        let sx = subexpressions(p0[0], p1[0], p2[0]);
        let sy = subexpressions(p0[1], p1[1], p2[1]);
        let sz = subexpressions(p0[2], p1[2], p2[2]);
        let contrib = [
            d[0] * sx.f1,
            d[0] * sx.f2,
            d[1] * sy.f2,
            d[2] * sz.f2,
            d[0] * sx.f3,
            d[1] * sy.f3,
            d[2] * sz.f3,
            d[0] * (p0[1] * sx.g0 + p1[1] * sx.g1 + p2[1] * sx.g2),
            d[1] * (p0[2] * sy.g0 + p1[2] * sy.g1 + p2[2] * sy.g2),
            d[2] * (p0[0] * sz.g0 + p1[0] * sz.g1 + p2[0] * sz.g2),
        ];
        for (bucket, value) in terms.iter_mut().zip(contrib) {
            bucket.push(value);
        }
    }
    const MULT: [f64; 10] = [
        1.0 / 6.0,
        1.0 / 24.0,
        1.0 / 24.0,
        1.0 / 24.0,
        1.0 / 60.0,
        1.0 / 60.0,
        1.0 / 60.0,
        1.0 / 120.0,
        1.0 / 120.0,
        1.0 / 120.0,
    ];
    let mut intg = [0.0; 10];
    for ((out, bucket), m) in intg.iter_mut().zip(terms.iter_mut()).zip(MULT) {
        *out = ordered_compensated_sum(bucket) * m;
    }
    if !intg.iter().all(|x| x.is_finite()) {
        return Err(MassError::NonFinite);
    }

    let volume = intg[0];
    let zero_volume = 1e-12 * extent * extent * extent;
    if volume.abs() <= zero_volume {
        return Err(MassError::Degenerate);
    }
    if volume < 0.0 {
        return Err(MassError::NegativeVolume);
    }
    let c = [intg[1] / volume, intg[2] / volume, intg[3] / volume];
    // Second moments about the center of mass (unit density).
    let xx = intg[4] - volume * c[0] * c[0];
    let yy = intg[5] - volume * c[1] * c[1];
    let zz = intg[6] - volume * c[2] * c[2];
    let xy = intg[7] - volume * c[0] * c[1];
    let yz = intg[8] - volume * c[1] * c[2];
    let zx = intg[9] - volume * c[2] * c[0];
    let r = density;
    let inertia = [
        [r * (yy + zz), -r * xy, -r * zx],
        [-r * xy, r * (xx + zz), -r * yz],
        [-r * zx, -r * yz, r * (xx + yy)],
    ];
    finish_solid(MassProps {
        mass: r * volume,
        center: add(c, origin),
        inertia,
    })
}

struct Sub {
    f1: f64,
    f2: f64,
    f3: f64,
    g0: f64,
    g1: f64,
    g2: f64,
}

fn subexpressions(w0: f64, w1: f64, w2: f64) -> Sub {
    let temp0 = w0 + w1;
    let f1 = temp0 + w2;
    let temp1 = w0 * w0;
    let temp2 = temp1 + w1 * temp0;
    let f2 = temp2 + w2 * f1;
    let f3 = w0 * temp1 + w1 * temp2 + w2 * f2;
    Sub {
        f1,
        f2,
        f3,
        g0: f2 + w0 * (f1 + w0),
        g1: f2 + w1 * (f1 + w1),
        g2: f2 + w2 * (f1 + w2),
    }
}

/// True when the mesh is a closed, consistently oriented surface: every
/// directed half-edge `(a, b)` occurs exactly once and its twin `(b, a)` also
/// occurs exactly once. This rejects open and non-manifold meshes, but also
/// individually flipped faces, non-orientable surfaces and duplicated
/// same-wound faces, which the x-flux volume integral alone cannot detect.
/// Edges joining a vertex to itself are rejected too. A uniformly
/// inward-wound mesh passes here and is caught as negative volume.
fn is_closed(tris: &[[u32; 3]]) -> bool {
    let mut half_edges: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    for t in tris {
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            if a == b {
                return false;
            }
            let count = half_edges.entry((a, b)).or_insert(0);
            *count = count.saturating_add(1);
        }
    }
    half_edges
        .iter()
        .all(|(&(a, b), &c)| c == 1 && half_edges.get(&(b, a)) == Some(&1))
}

// ------------------------------------------------------------------ analytic

/// Solid box centered at the origin with the given half extents.
pub fn solid_box(half_extents: V3, density: f64) -> Result<MassProps, MassError> {
    check_density(density)?;
    for &h in &half_extents {
        check_dimension(h)?;
    }
    let [a, b, c] = half_extents;
    let m = 8.0 * a * b * c * density;
    finish_solid(diagonal(
        m,
        m * (b * b + c * c) / 3.0,
        m * (a * a + c * c) / 3.0,
        m * (a * a + b * b) / 3.0,
    ))
}

/// Solid sphere of radius `r` centered at the origin.
pub fn solid_sphere(r: f64, density: f64) -> Result<MassProps, MassError> {
    check_density(density)?;
    check_dimension(r)?;
    let m = 4.0 / 3.0 * std::f64::consts::PI * r * r * r * density;
    let i = 0.4 * m * r * r;
    finish_solid(diagonal(m, i, i, i))
}

/// Solid cylinder of radius `r` and full height `h` along Y, centered at the
/// origin.
pub fn solid_cylinder(r: f64, h: f64, density: f64) -> Result<MassProps, MassError> {
    check_density(density)?;
    check_dimension(r)?;
    check_dimension(h)?;
    let m = std::f64::consts::PI * r * r * h * density;
    let side = m * (3.0 * r * r + h * h) / 12.0;
    finish_solid(diagonal(m, side, 0.5 * m * r * r, side))
}

/// Solid capsule along Y centered at the origin: a cylinder of radius `r` and
/// height `h` (the straight segment, `h >= 0`) capped by two hemispheres of
/// radius `r`. Total length is `h + 2r`; `h == 0` gives a sphere.
pub fn solid_capsule(r: f64, h: f64, density: f64) -> Result<MassProps, MassError> {
    check_density(density)?;
    check_dimension(r)?;
    if !h.is_finite() {
        return Err(MassError::NonFinite);
    }
    if h < 0.0 {
        return Err(MassError::Degenerate);
    }
    let pi = std::f64::consts::PI;
    let mc = pi * r * r * h * density;
    let ms = 4.0 / 3.0 * pi * r * r * r * density;
    let axial = 0.5 * mc * r * r + 0.4 * ms * r * r;
    // Each hemisphere: 83/320 m r^2 about its own centroid, which sits 3r/8
    // from the flat face; summing both with the parallel-axis shift gives
    // ms (2r^2/5 + h^2/4 + 3hr/8).
    let side =
        mc * (3.0 * r * r + h * h) / 12.0 + ms * (0.4 * r * r + 0.25 * h * h + 0.375 * h * r);
    finish_solid(diagonal(mc + ms, side, axial, side))
}

// ---------------------------------------------------------------- operations

/// Combine bodies into one about their merged center of mass.
///
/// Each body's inertia is shifted to the merged center with the parallel-axis
/// theorem and summed. An empty list gives [`MassError::EmptyMesh`].
pub fn combine(bodies: &[MassProps]) -> Result<MassProps, MassError> {
    if bodies.is_empty() {
        return Err(MassError::EmptyMesh);
    }
    for b in bodies {
        validate(b)?;
    }
    let mass: f64 = bodies.iter().map(|b| b.mass).sum();
    if !mass.is_finite() {
        return Err(MassError::NonFinite);
    }
    // Weights b.mass / mass lie in (0, 1], so neither a reciprocal of a
    // subnormal mass nor a product with a tiny mass can overflow or underflow.
    let mut center = [0.0; 3];
    for b in bodies {
        center = add(center, scale(b.center, b.mass / mass));
    }
    let mut inertia = [[0.0; 3]; 3];
    for b in bodies {
        let shifted = mat_add(
            &b.inertia,
            &parallel_axis_term(b.mass, sub(b.center, center)),
        );
        inertia = mat_add(&inertia, &shifted);
    }
    finish(MassProps {
        mass,
        center,
        inertia: symmetrize(&inertia),
    })
}

impl MassProps {
    /// The same body moved rigidly by `offset`.
    ///
    /// The center moves; the inertia about the center is unchanged (by the
    /// parallel-axis theorem the inertia about any fixed world point changes,
    /// see [`MassProps::inertia_about`]).
    pub fn translated(&self, offset: V3) -> Result<MassProps, MassError> {
        validate(self)?;
        if !finite_v3(&offset) {
            return Err(MassError::NonFinite);
        }
        finish(MassProps {
            center: add(self.center, offset),
            ..*self
        })
    }

    /// The same body rotated about the world origin by rotation matrix `r`:
    /// the center becomes `R c` and the inertia `R I Rᵀ`.
    ///
    /// `r` must be orthonormal with determinant +1 (tolerance 1e-9), otherwise
    /// [`MassError::Degenerate`].
    pub fn rotated(&self, r: M3) -> Result<MassProps, MassError> {
        validate(self)?;
        if !finite_m3(&r) {
            return Err(MassError::NonFinite);
        }
        let rtr = mat_mul(&transpose(&r), &r);
        for (i, row) in rtr.iter().enumerate() {
            for (j, &v) in row.iter().enumerate() {
                let want = if i == j { 1.0 } else { 0.0 };
                if (v - want).abs() > 1e-9 {
                    return Err(MassError::Degenerate);
                }
            }
        }
        if det(&r) <= 0.0 {
            return Err(MassError::Degenerate);
        }
        let inertia = symmetrize(&mat_mul(&mat_mul(&r, &self.inertia), &transpose(&r)));
        finish(MassProps {
            mass: self.mass,
            center: mat_vec(&r, self.center),
            inertia,
        })
    }

    /// Inertia tensor about an arbitrary world `point` (world axes), by the
    /// parallel-axis theorem: `I_c + m (|d|² E − d dᵀ)` with `d = c − point`.
    pub fn inertia_about(&self, point: V3) -> Result<M3, MassError> {
        validate(self)?;
        if !finite_v3(&point) {
            return Err(MassError::NonFinite);
        }
        let out = mat_add(
            &self.inertia,
            &parallel_axis_term(self.mass, sub(self.center, point)),
        );
        if finite_m3(&out) {
            Ok(out)
        } else {
            Err(MassError::NonFinite)
        }
    }

    /// Principal moments (ascending) and axes of the inertia about the center.
    ///
    /// Uses a cyclic Jacobi eigen-solver (at most 50 sweeps, relative
    /// off-diagonal tolerance 1e-14). Sign convention: the first two axes have
    /// their largest-magnitude component positive (first such component on a
    /// tie); the third is their cross product, so the frame is right-handed.
    pub fn principal(&self) -> Result<Principal, MassError> {
        validate(self)?;
        let (values, vectors) = jacobi_eigen(&symmetrize(&self.inertia));
        let mut order = [0usize, 1, 2];
        order.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
        let moments = [values[order[0]], values[order[1]], values[order[2]]];
        let mut axes = [[0.0; 3]; 3];
        for (k, &src) in order.iter().take(2).enumerate() {
            let mut v = column(&vectors, src);
            let mut big = 0;
            for i in 1..3 {
                if v[i].abs() > v[big].abs() {
                    big = i;
                }
            }
            if v[big] < 0.0 {
                v = scale(v, -1.0);
            }
            set_column(&mut axes, k, v);
        }
        let third = cross(column(&axes, 0), column(&axes, 1));
        set_column(&mut axes, 2, third);
        if finite_v3(&moments) && finite_m3(&axes) {
            Ok(Principal { moments, axes })
        } else {
            Err(MassError::NonFinite)
        }
    }
}

/// Cyclic Jacobi eigen-decomposition of a symmetric 3x3 matrix.
/// Returns eigenvalues and eigenvectors (as columns), unsorted.
fn jacobi_eigen(m: &M3) -> (V3, M3) {
    const MAX_SWEEPS: usize = 50;
    const TOL: f64 = 1e-14;
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    // Normalize to entries in [-1, 1] so the squared norms below cannot
    // overflow or underflow for very large or very small tensors; the
    // eigenvalues are scaled back at the end (eigenvectors are unchanged).
    let scale_factor = m.iter().flatten().fold(0.0_f64, |acc, x| acc.max(x.abs()));
    if scale_factor == 0.0 {
        return ([0.0; 3], v);
    }
    let mut a = m.map(|row| row.map(|x| x / scale_factor));
    let norm = a.iter().flatten().map(|x| x * x).sum::<f64>().sqrt();
    for _ in 0..MAX_SWEEPS {
        let off = (a[0][1] * a[0][1] + a[0][2] * a[0][2] + a[1][2] * a[1][2]).sqrt();
        if off <= TOL * norm {
            break;
        }
        for (p, q) in [(0, 1), (0, 2), (1, 2)] {
            let apq = a[p][q];
            if apq == 0.0 {
                continue;
            }
            let theta = (a[q][q] - a[p][p]) / (2.0 * apq);
            let root = theta.hypot(1.0);
            let t = if theta >= 0.0 {
                1.0 / (theta + root)
            } else {
                -1.0 / (-theta + root)
            };
            let c = 1.0 / t.hypot(1.0);
            let s = t * c;
            for row in a.iter_mut() {
                let (akp, akq) = (row[p], row[q]);
                row[p] = c * akp - s * akq;
                row[q] = s * akp + c * akq;
            }
            for k in 0..3 {
                let (apk, aqk) = (a[p][k], a[q][k]);
                a[p][k] = c * apk - s * aqk;
                a[q][k] = s * apk + c * aqk;
            }
            a[p][q] = 0.0;
            a[q][p] = 0.0;
            for row in v.iter_mut() {
                let (vkp, vkq) = (row[p], row[q]);
                row[p] = c * vkp - s * vkq;
                row[q] = s * vkp + c * vkq;
            }
        }
    }
    (
        [
            a[0][0] * scale_factor,
            a[1][1] * scale_factor,
            a[2][2] * scale_factor,
        ],
        v,
    )
}

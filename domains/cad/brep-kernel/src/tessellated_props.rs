//! Mass properties of closed triangle meshes.
//!
//! [`MeshProps::compute`] integrates the polynomials `1, x, y, z, x^2, y^2, z^2, xy, yz, zx`
//! over the solid bounded by a closed, consistently oriented triangle mesh using the
//! divergence theorem (Mirtich 1996, in the per-triangle form given by Eberly). Before
//! integrating, vertices are translated to an interior reference point (the centre of the
//! referenced vertices' bounding box) so that far-from-origin meshes do not lose precision
//! to cancellation; the parallel axis theorem moves the results back.
//!
//! The input is validated first and the function fails closed with a typed
//! [`PropsError`]: every edge must be shared by exactly two triangles that traverse it in
//! opposite directions, every index must be in range and distinct within its triangle and
//! every coordinate must be finite.
//!
//! An inward-oriented (inverted) mesh is accepted: it yields a negative
//! [`MeshProps::signed_volume`] and sets [`MeshProps::flipped`], while mass, centroid and
//! inertia use the absolute volume.
//!
//! All sums use compensated (Neumaier) summation, so results are reproducible to a few
//! ulps regardless of triangle order. Principal axes come from a cyclic Jacobi eigen
//! solver with a fixed sweep cap and a canonical sign convention.

use std::collections::BTreeMap;
use std::fmt;

/// Maximum number of cyclic Jacobi sweeps. A symmetric 3x3 matrix converges
/// quadratically in well under ten sweeps; the cap only guarantees termination.
const MAX_JACOBI_SWEEPS: usize = 64;

/// Relative volume floor: `|V| <= ZERO_VOLUME_REL * extent^3` is rejected as zero volume.
const ZERO_VOLUME_REL: f64 = 1e-12;

/// Typed failures of [`MeshProps::compute`].
#[derive(Debug, Clone, PartialEq)]
pub enum PropsError {
    /// No positions or no triangles were supplied.
    Empty,
    /// The density is not finite or not strictly positive.
    InvalidDensity { density: f64 },
    /// A vertex has a NaN or infinite coordinate.
    NonFinite { vertex: usize },
    /// A triangle references a vertex index past the end of `positions`.
    IndexOutOfRange {
        triangle: usize,
        index: u32,
        vertex_count: usize,
    },
    /// A triangle repeats a vertex index.
    DegenerateTriangle { triangle: usize },
    /// An edge is used by only one triangle, so the mesh is not closed.
    OpenBoundary { edge: [u32; 2] },
    /// Two triangles traverse a shared edge in the same direction.
    InconsistentOrientation { edge: [u32; 2] },
    /// An edge is shared by more than two triangles.
    NonManifoldEdge { edge: [u32; 2], uses: usize },
    /// The enclosed volume is zero relative to the mesh extent.
    ZeroVolume { volume: f64 },
    /// The integration overflowed to a non-finite value.
    NonFiniteResult,
}

impl fmt::Display for PropsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "mesh has no positions or no triangles"),
            Self::InvalidDensity { density } => {
                write!(f, "density {density} must be finite and > 0")
            }
            Self::NonFinite { vertex } => write!(f, "vertex {vertex} has a non-finite coordinate"),
            Self::IndexOutOfRange {
                triangle,
                index,
                vertex_count,
            } => write!(
                f,
                "triangle {triangle} references vertex {index} but only {vertex_count} exist"
            ),
            Self::DegenerateTriangle { triangle } => {
                write!(f, "triangle {triangle} repeats a vertex index")
            }
            Self::OpenBoundary { edge } => {
                write!(
                    f,
                    "edge {}-{} is used by only one triangle",
                    edge[0], edge[1]
                )
            }
            Self::InconsistentOrientation { edge } => write!(
                f,
                "edge {}-{} is traversed in the same direction by two triangles",
                edge[0], edge[1]
            ),
            Self::NonManifoldEdge { edge, uses } => write!(
                f,
                "edge {}-{} is shared by {uses} triangles (expected 2)",
                edge[0], edge[1]
            ),
            Self::ZeroVolume { volume } => write!(f, "enclosed volume {volume} is zero"),
            Self::NonFiniteResult => write!(f, "mass property integration overflowed"),
        }
    }
}

impl std::error::Error for PropsError {}

/// Volume, mass, centroid and inertia of the solid bounded by a closed triangle mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshProps {
    /// Sum of triangle areas.
    pub surface_area: f64,
    /// Signed enclosed volume: positive for outward-facing (counter-clockwise seen from
    /// outside) triangles, negative for an inverted mesh.
    pub signed_volume: f64,
    /// True when the mesh is inward-oriented (`signed_volume < 0`).
    pub flipped: bool,
    /// Density used for the mass properties.
    pub density: f64,
    /// `density * |signed_volume|`.
    pub mass: f64,
    /// Centre of mass.
    pub centroid: [f64; 3],
    /// Inertia tensor about the centroid (row-major, symmetric, products of inertia
    /// carry the conventional minus sign).
    pub inertia_centroid: [[f64; 3]; 3],
    /// Inertia tensor about the coordinate origin.
    pub inertia_origin: [[f64; 3]; 3],
    /// Eigenvalues of `inertia_centroid`, sorted ascending.
    pub principal_moments: [f64; 3],
    /// Unit principal axes; `principal_axes[i]` belongs to `principal_moments[i]`. The
    /// rows form a right-handed orthonormal frame.
    pub principal_axes: [[f64; 3]; 3],
}

impl MeshProps {
    /// Computes the mass properties of the closed mesh `positions`/`triangles` with a
    /// uniform `density`.
    pub fn compute(
        positions: &[[f64; 3]],
        triangles: &[[u32; 3]],
        density: f64,
    ) -> Result<Self, PropsError> {
        if positions.is_empty() || triangles.is_empty() {
            return Err(PropsError::Empty);
        }
        if !density.is_finite() || density <= 0.0 {
            return Err(PropsError::InvalidDensity { density });
        }
        if let Some(vertex) = positions
            .iter()
            .position(|p| p.iter().any(|c| !c.is_finite()))
        {
            return Err(PropsError::NonFinite { vertex });
        }
        validate_indices(positions.len(), triangles)?;
        validate_topology(triangles)?;

        let (reference, extent) = reference_point(positions, triangles);
        let moments = integrate(positions, triangles, reference);
        if !moments.is_finite() {
            return Err(PropsError::NonFiniteResult);
        }

        let signed_volume = moments.values[0];
        let volume = signed_volume.abs();
        if volume == 0.0 || volume <= ZERO_VOLUME_REL * extent * extent * extent {
            return Err(PropsError::ZeroVolume {
                volume: signed_volume,
            });
        }
        let flipped = signed_volume < 0.0;
        let sign = if flipped { -1.0 } else { 1.0 };
        let v = moments.values.map(|x| x * sign);

        let mass = density * volume;
        // Centroid relative to the reference point.
        let c_rel = [v[1] / volume, v[2] / volume, v[3] / volume];
        let centroid = [
            reference[0] + c_rel[0],
            reference[1] + c_rel[1],
            reference[2] + c_rel[2],
        ];

        // Second-moment tensor about the reference point, then shifted to the centroid.
        let s_ref = [[v[4], v[7], v[9]], [v[7], v[5], v[8]], [v[9], v[8], v[6]]];
        let mut s_c = [[0.0; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                s_c[i][j] = density * s_ref[i][j] - mass * c_rel[i] * c_rel[j];
            }
        }
        // Symmetrise exactly so downstream consumers can rely on it.
        for i in 0..3 {
            for j in (i + 1)..3 {
                let avg = 0.5 * (s_c[i][j] + s_c[j][i]);
                s_c[i][j] = avg;
                s_c[j][i] = avg;
            }
        }
        let inertia_centroid = inertia_from_second_moment(&s_c);
        let inertia_origin = shift_inertia(&inertia_centroid, mass, centroid);

        let (principal_moments, principal_axes) = principal_frame(&inertia_centroid);

        let props = Self {
            surface_area: moments.area,
            signed_volume,
            flipped,
            density,
            mass,
            centroid,
            inertia_centroid,
            inertia_origin,
            principal_moments,
            principal_axes,
        };
        if !props.is_finite() {
            return Err(PropsError::NonFiniteResult);
        }
        Ok(props)
    }

    /// Absolute enclosed volume.
    pub fn volume(&self) -> f64 {
        self.signed_volume.abs()
    }

    /// Inertia tensor about an arbitrary `point` (parallel axis theorem from the centroid).
    pub fn inertia_about(&self, point: [f64; 3]) -> [[f64; 3]; 3] {
        let d = [
            self.centroid[0] - point[0],
            self.centroid[1] - point[1],
            self.centroid[2] - point[2],
        ];
        shift_inertia(&self.inertia_centroid, self.mass, d)
    }

    fn is_finite(&self) -> bool {
        let scalars = [self.surface_area, self.signed_volume, self.mass];
        scalars.iter().all(|x| x.is_finite())
            && self.centroid.iter().all(|x| x.is_finite())
            && self.principal_moments.iter().all(|x| x.is_finite())
            && [
                &self.inertia_centroid,
                &self.inertia_origin,
                &self.principal_axes,
            ]
            .iter()
            .all(|m| m.iter().flatten().all(|x| x.is_finite()))
    }
}

fn validate_indices(vertex_count: usize, triangles: &[[u32; 3]]) -> Result<(), PropsError> {
    for (t, tri) in triangles.iter().enumerate() {
        for &index in tri {
            if usize::try_from(index).map_or(true, |i| i >= vertex_count) {
                return Err(PropsError::IndexOutOfRange {
                    triangle: t,
                    index,
                    vertex_count,
                });
            }
        }
        if tri[0] == tri[1] || tri[1] == tri[2] || tri[0] == tri[2] {
            return Err(PropsError::DegenerateTriangle { triangle: t });
        }
    }
    Ok(())
}

/// Checks that every undirected edge is used exactly twice, once in each direction.
/// Problems are reported for the smallest offending edge in `(min, max)` order so the
/// error is independent of triangle order.
fn validate_topology(triangles: &[[u32; 3]]) -> Result<(), PropsError> {
    // (min, max) -> (uses as min->max, uses as max->min)
    let mut edges: BTreeMap<(u32, u32), (usize, usize)> = BTreeMap::new();
    for tri in triangles {
        for k in 0..3 {
            let a = tri[k];
            let b = tri[(k + 1) % 3];
            let entry = edges.entry((a.min(b), a.max(b))).or_insert((0, 0));
            if a < b {
                entry.0 += 1;
            } else {
                entry.1 += 1;
            }
        }
    }
    for (&(lo, hi), &(fwd, bwd)) in &edges {
        let edge = [lo, hi];
        let uses = fwd + bwd;
        match uses {
            1 => return Err(PropsError::OpenBoundary { edge }),
            2 if fwd != 1 => return Err(PropsError::InconsistentOrientation { edge }),
            2 => {}
            _ => return Err(PropsError::NonManifoldEdge { edge, uses }),
        }
    }
    Ok(())
}

/// Centre of the bounding box of the referenced vertices and its largest extent.
fn reference_point(positions: &[[f64; 3]], triangles: &[[u32; 3]]) -> ([f64; 3], f64) {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for tri in triangles {
        for &i in tri {
            let p = positions[i as usize];
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
    }
    let center = [
        0.5 * lo[0] + 0.5 * hi[0],
        0.5 * lo[1] + 0.5 * hi[1],
        0.5 * lo[2] + 0.5 * hi[2],
    ];
    let extent = (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f64::max);
    (center, extent)
}

/// Neumaier compensated sum.
#[derive(Debug, Clone, Copy, Default)]
struct Accum {
    sum: f64,
    comp: f64,
}

impl Accum {
    fn add(&mut self, x: f64) {
        let t = self.sum + x;
        if self.sum.abs() >= x.abs() {
            self.comp += (self.sum - t) + x;
        } else {
            self.comp += (x - t) + self.sum;
        }
        self.sum = t;
    }

    fn value(self) -> f64 {
        self.sum + self.comp
    }
}

/// Volume integrals of `1, x, y, z, x^2, y^2, z^2, xy, yz, zx` about the reference point
/// plus the surface area.
struct Moments {
    values: [f64; 10],
    area: f64,
}

impl Moments {
    fn is_finite(&self) -> bool {
        self.area.is_finite() && self.values.iter().all(|x| x.is_finite())
    }
}

/// Eberly's per-triangle subexpressions for one coordinate.
fn subexpressions(w0: f64, w1: f64, w2: f64) -> [f64; 6] {
    let temp0 = w0 + w1;
    let f1 = temp0 + w2;
    let temp1 = w0 * w0;
    let temp2 = temp1 + w1 * temp0;
    let f2 = temp2 + w2 * f1;
    let f3 = w0 * temp1 + w1 * temp2 + w2 * f2;
    let g0 = f2 + w0 * (f1 + w0);
    let g1 = f2 + w1 * (f1 + w1);
    let g2 = f2 + w2 * (f1 + w2);
    [f1, f2, f3, g0, g1, g2]
}

fn integrate(positions: &[[f64; 3]], triangles: &[[u32; 3]], reference: [f64; 3]) -> Moments {
    let mut acc = [Accum::default(); 10];
    let mut area = Accum::default();
    let local = |i: u32| {
        let p = positions[i as usize];
        [
            p[0] - reference[0],
            p[1] - reference[1],
            p[2] - reference[2],
        ]
    };
    for tri in triangles {
        let [x0, y0, z0] = local(tri[0]);
        let [x1, y1, z1] = local(tri[1]);
        let [x2, y2, z2] = local(tri[2]);

        let (a1, b1, c1) = (x1 - x0, y1 - y0, z1 - z0);
        let (a2, b2, c2) = (x2 - x0, y2 - y0, z2 - z0);
        let d0 = b1 * c2 - b2 * c1;
        let d1 = a2 * c1 - a1 * c2;
        let d2 = a1 * b2 - a2 * b1;
        area.add(0.5 * (d0 * d0 + d1 * d1 + d2 * d2).sqrt());

        let [f1x, f2x, f3x, g0x, g1x, g2x] = subexpressions(x0, x1, x2);
        let [_, f2y, f3y, g0y, g1y, g2y] = subexpressions(y0, y1, y2);
        let [_, f2z, f3z, g0z, g1z, g2z] = subexpressions(z0, z1, z2);

        acc[0].add(d0 * f1x);
        acc[1].add(d0 * f2x);
        acc[2].add(d1 * f2y);
        acc[3].add(d2 * f2z);
        acc[4].add(d0 * f3x);
        acc[5].add(d1 * f3y);
        acc[6].add(d2 * f3z);
        acc[7].add(d0 * (y0 * g0x + y1 * g1x + y2 * g2x));
        acc[8].add(d1 * (z0 * g0y + z1 * g1y + z2 * g2y));
        acc[9].add(d2 * (x0 * g0z + x1 * g1z + x2 * g2z));
    }
    const SCALE: [f64; 10] = [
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
    let mut values = [0.0; 10];
    for k in 0..10 {
        values[k] = acc[k].value() * SCALE[k];
    }
    Moments {
        values,
        area: area.value(),
    }
}

/// `I = tr(S) E - S` for a second-moment tensor `S = ∫ ρ r rᵀ dV`.
fn inertia_from_second_moment(s: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let trace = s[0][0] + s[1][1] + s[2][2];
    let mut inertia = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            inertia[i][j] = if i == j { trace - s[i][i] } else { -s[i][j] };
        }
    }
    inertia
}

/// Parallel axis theorem: inertia about a point at offset `-d` from the centroid, where
/// `d` is the centroid relative to the new point.
fn shift_inertia(inertia_c: &[[f64; 3]; 3], mass: f64, d: [f64; 3]) -> [[f64; 3]; 3] {
    let d2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    let mut out = *inertia_c;
    for i in 0..3 {
        for j in 0..3 {
            let delta = if i == j { d2 } else { 0.0 };
            out[i][j] += mass * (delta - d[i] * d[j]);
        }
    }
    out
}

/// Sorted eigenvalues and a canonical right-handed orthonormal eigenvector frame.
fn principal_frame(m: &[[f64; 3]; 3]) -> ([f64; 3], [[f64; 3]; 3]) {
    let (values, vectors) = jacobi_eigen(m);
    let mut order = [0usize, 1, 2];
    order.sort_by(|&a, &b| values[a].total_cmp(&values[b]).then(a.cmp(&b)));
    let moments = order.map(|k| values[k]);
    let column = |k: usize| [vectors[0][k], vectors[1][k], vectors[2][k]];
    let a0 = canonical_sign(normalize(column(order[0])));
    let a1 = canonical_sign(normalize(column(order[1])));
    let a2 = normalize(cross(a0, a1));
    (moments, [a0, a1, a2])
}

/// Cyclic Jacobi eigen solver for a symmetric 3x3 matrix. Returns eigenvalues and the
/// eigenvector matrix whose columns are the eigenvectors.
///
/// The matrix is normalised by its largest absolute entry before the sweeps so that the
/// squared norms and `2 * apq` can neither overflow nor underflow for any finite input
/// (entries near `sqrt(f64::MAX)` or `sqrt(f64::MIN_POSITIVE)` would otherwise make the
/// convergence test pass on sweep 0 and return the unrotated diagonal).
fn jacobi_eigen(m: &[[f64; 3]; 3]) -> ([f64; 3], [[f64; 3]; 3]) {
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let scale = m.iter().flatten().map(|x| x.abs()).fold(0.0_f64, f64::max);
    if scale == 0.0 || !scale.is_finite() {
        return ([m[0][0], m[1][1], m[2][2]], v);
    }
    let mut a = m.map(|row| row.map(|x| x / scale));
    let frob2: f64 = a.iter().flatten().map(|x| x * x).sum();
    for _ in 0..MAX_JACOBI_SWEEPS {
        let off = a[0][1] * a[0][1] + a[0][2] * a[0][2] + a[1][2] * a[1][2];
        if off == 0.0 || off <= frob2 * 1e-34 {
            break;
        }
        for (p, q, r) in [(0usize, 1usize, 2usize), (0, 2, 1), (1, 2, 0)] {
            let apq = a[p][q];
            if apq == 0.0 {
                continue;
            }
            let theta = (a[q][q] - a[p][p]) / (2.0 * apq);
            let t = if theta.abs() > 1e150 {
                0.5 / theta
            } else {
                theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt())
            };
            let c = 1.0 / (t * t + 1.0).sqrt();
            let s = t * c;
            a[p][p] -= t * apq;
            a[q][q] += t * apq;
            a[p][q] = 0.0;
            a[q][p] = 0.0;
            let arp = a[r][p];
            let arq = a[r][q];
            a[r][p] = c * arp - s * arq;
            a[p][r] = a[r][p];
            a[r][q] = s * arp + c * arq;
            a[q][r] = a[r][q];
            for row in &mut v {
                let vp = row[p];
                let vq = row[q];
                row[p] = c * vp - s * vq;
                row[q] = s * vp + c * vq;
            }
        }
    }
    ([a[0][0] * scale, a[1][1] * scale, a[2][2] * scale], v)
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize(a: [f64; 3]) -> [f64; 3] {
    let n = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
    if n > 0.0 {
        [a[0] / n, a[1] / n, a[2] / n]
    } else {
        a
    }
}

/// Flips `a` so that its largest-magnitude component (first on ties) is positive.
fn canonical_sign(a: [f64; 3]) -> [f64; 3] {
    let mut k = 0;
    for i in 1..3 {
        if a[i].abs() > a[k].abs() {
            k = i;
        }
    }
    if a[k] < 0.0 { [-a[0], -a[1], -a[2]] } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jacobi_diagonalises_dense_symmetric_matrix() {
        let m = [[4.0, 1.0, -2.0], [1.0, 2.0, 0.5], [-2.0, 0.5, 3.0]];
        let (values, axes) = principal_frame(&m);
        for (lambda, axis) in values.iter().zip(axes.iter()) {
            for i in 0..3 {
                let mv: f64 = (0..3).map(|j| m[i][j] * axis[j]).sum();
                assert!((mv - lambda * axis[i]).abs() < 1e-12);
            }
        }
        assert!(values[0] <= values[1] && values[1] <= values[2]);
        let trace: f64 = values.iter().sum();
        assert!((trace - 9.0).abs() < 1e-12);
    }

    #[test]
    fn neumaier_recovers_small_terms() {
        let mut acc = Accum::default();
        for x in [1e16, 1.0, -1e16, 1.0] {
            acc.add(x);
        }
        assert_eq!(acc.value(), 2.0);
    }
}

//! Exact polyhedral mass properties (volume, mass, centroid, inertia tensor, and principal axes)
//! for closed triangular surface meshes.
//!
//! # Algorithm
//!
//! Uses the Mirtich / Eberly divergence-theorem tetrahedral decomposition shifted to a
//! mesh-local reference point for numerical stability under large world translations,
//! followed by the parallel-axis shift to the centroid and cyclic Jacobi
//! eigen-decomposition (up to 50 sweeps) to obtain ascending principal moments and a
//! right-handed orthonormal eigenbasis.

use std::fmt;

/// Maximum permitted fraction of degenerate (zero-area) triangles before [`compute`] rejects a mesh.
pub const MAX_DEGENERATE_TRIANGLE_FRACTION: f64 = 0.05;

/// Maximum number of cyclic Jacobi sweeps performed when diagonalising the inertia tensor.
pub const MAX_JACOBI_SWEEPS: usize = 50;

/// Relative area threshold (`2 * area <= DEGENERATE_AREA_REL_EPS * max_edge_sq`) for flagging
/// zero-area triangles in a scale- and rotation-invariant way.
const DEGENERATE_AREA_REL_EPS: f64 = 1e-12;

/// Relative volume threshold (`|V| <= VOLUME_REL_EPS * max_edge^3`) separating degenerate
/// zero-volume meshes from valid solids and inverted-winding meshes.
const VOLUME_REL_EPS: f64 = 1e-12;

/// Relative tolerance on the inertia triangle inequality `I_0 + I_1 >= I_2`.
const TRIANGLE_INEQ_REL_TOL: f64 = 1e-12;

/// Indexed triangle surface mesh in 3D Cartesian coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct TriMesh {
    /// Vertex positions `[x, y, z]`.
    pub vertices: Vec<[f64; 3]>,
    /// Counter-clockwise (outward-oriented) triangle vertex index triples `[i0, i1, i2]`.
    pub indices: Vec<[u32; 3]>,
}

/// Exact rigid-body mass properties of a solid fragment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MassProps {
    /// Enclosed positive volume.
    pub volume: f64,
    /// Total mass (`volume * density`, or sum of fragment masses when merged).
    pub mass: f64,
    /// Center of mass in world coordinates.
    pub centroid: [f64; 3],
    /// Symmetric `3x3` inertia tensor about [`Self::centroid`] in world coordinates.
    pub inertia_about_centroid: [[f64; 3]; 3],
    /// Principal moments of inertia sorted ascending: `I_0 <= I_1 <= I_2`.
    pub principal_moments: [f64; 3],
    /// Right-handed orthonormal `3x3` rotation matrix `R` whose columns are the unit
    /// principal axes corresponding to [`Self::principal_moments`], satisfying
    /// `R^T * inertia_about_centroid * R = diag(principal_moments)` and `det(R) = +1`.
    pub principal_axes: [[f64; 3]; 3],
}

/// Errors returned by [`compute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MassError {
    /// Mesh has no vertices or no triangles.
    EmptyMesh,
    /// Triangle references a vertex index outside `0..vertices.len()`.
    IndexOutOfRange {
        triangle: usize,
        index: u32,
        vertex_count: usize,
    },
    /// A vertex coordinate is `NaN` or infinite.
    NonFiniteCoordinate { vertex: usize },
    /// Density is non-finite or `<= 0.0`.
    InvalidDensity,
    /// Fraction of zero-area triangles exceeds [`MAX_DEGENERATE_TRIANGLE_FRACTION`].
    TooManyDegenerateTriangles {
        degenerate_count: usize,
        triangle_count: usize,
    },
    /// Mesh is not a closed, consistently oriented edge-manifold surface.
    NotClosed,
    /// Enclosed signed volume is negative, indicating inward-facing triangle winding.
    InvertedWinding,
    /// Enclosed volume is effectively zero relative to the mesh scale.
    DegenerateVolume,
    /// An intermediate or final quantity overflowed or became non-finite.
    NonFiniteResult,
    /// Computed inertia tensor failed symmetry, positive-definiteness, or triangle-inequality checks.
    InvalidInertiaTensor,
}

impl fmt::Display for MassError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyMesh => write!(f, "triangle mesh is empty"),
            Self::IndexOutOfRange {
                triangle,
                index,
                vertex_count,
            } => write!(
                f,
                "triangle {triangle} references vertex index {index} out of range (vertex count {vertex_count})"
            ),
            Self::NonFiniteCoordinate { vertex } => {
                write!(f, "vertex {vertex} contains a non-finite coordinate")
            }
            Self::InvalidDensity => write!(f, "density must be finite and strictly positive"),
            Self::TooManyDegenerateTriangles {
                degenerate_count,
                triangle_count,
            } => write!(
                f,
                "degenerate triangle fraction ({degenerate_count}/{triangle_count}) exceeds threshold {MAX_DEGENERATE_TRIANGLE_FRACTION}"
            ),
            Self::NotClosed => {
                write!(
                    f,
                    "mesh is not closed (edge-manifold check requires each directed edge to have exactly one opposite)"
                )
            }
            Self::InvertedWinding => {
                write!(f, "mesh has negative signed volume (inverted winding)")
            }
            Self::DegenerateVolume => write!(f, "mesh has effectively zero enclosed volume"),
            Self::NonFiniteResult => {
                write!(
                    f,
                    "mass property computation overflowed to a non-finite value"
                )
            }
            Self::InvalidInertiaTensor => {
                write!(
                    f,
                    "computed inertia tensor is not symmetric positive definite or violates the triangle inequality"
                )
            }
        }
    }
}

impl std::error::Error for MassError {}

/// Checks whether `mesh` is a closed, consistently oriented edge-manifold triangle surface.
///
/// Every directed edge `(u, v)` must appear at most once and have its exact opposite `(v, u)`
/// present once; triangles must have three distinct in-range vertex indices and a closed
/// 3D polyhedron must have at least four faces.
#[must_use]
pub fn is_closed(mesh: &TriMesh) -> bool {
    let n_verts = mesh.vertices.len();
    let n_tris = mesh.indices.len();
    if n_verts == 0 || n_tris < 4 {
        return false;
    }

    let mut edges: Vec<(u32, u32)> = Vec::with_capacity(n_tris.saturating_mul(3));
    for &[a, b, c] in &mesh.indices {
        if a == b || b == c || c == a {
            return false;
        }
        if (a as usize) >= n_verts || (b as usize) >= n_verts || (c as usize) >= n_verts {
            return false;
        }
        edges.push((a, b));
        edges.push((b, c));
        edges.push((c, a));
    }

    edges.sort_unstable();
    if edges.windows(2).any(|w| w[0] == w[1]) {
        return false;
    }

    edges
        .iter()
        .all(|&(u, v)| edges.binary_search(&(v, u)).is_ok())
}

/// Computes exact mass properties for a closed outward-wound triangular mesh with uniform `density`.
///
/// # Validation
///
/// Fails closed on:
/// - `density <= 0.0` or non-finite density ([`MassError::InvalidDensity`]),
/// - empty vertex or index lists ([`MassError::EmptyMesh`]),
/// - non-finite vertex coordinates ([`MassError::NonFiniteCoordinate`]),
/// - out-of-range triangle vertex indices ([`MassError::IndexOutOfRange`]),
/// - degenerate (zero-area) triangle fraction above [`MAX_DEGENERATE_TRIANGLE_FRACTION`]
///   ([`MassError::TooManyDegenerateTriangles`]),
/// - open or non-manifold meshes ([`MassError::NotClosed`]),
/// - negative enclosed volume ([`MassError::InvertedWinding`]),
/// - near-zero enclosed volume ([`MassError::DegenerateVolume`]),
/// - numerical overflow or invalid inertia tensor invariants
///   ([`MassError::NonFiniteResult`], [`MassError::InvalidInertiaTensor`]).
pub fn compute(mesh: &TriMesh, density: f64) -> Result<MassProps, MassError> {
    if !density.is_finite() || density <= 0.0 {
        return Err(MassError::InvalidDensity);
    }
    if mesh.vertices.is_empty() || mesh.indices.is_empty() {
        return Err(MassError::EmptyMesh);
    }

    for (vertex, coords) in mesh.vertices.iter().enumerate() {
        if !is_finite_vec3(*coords) {
            return Err(MassError::NonFiniteCoordinate { vertex });
        }
    }

    let vertex_count = mesh.vertices.len();
    for (triangle, &[i0, i1, i2]) in mesh.indices.iter().enumerate() {
        for index in [i0, i1, i2] {
            if (index as usize) >= vertex_count {
                return Err(MassError::IndexOutOfRange {
                    triangle,
                    index,
                    vertex_count,
                });
            }
        }
    }

    // Compute a scale- and rotation-invariant characteristic edge length squared across triangles.
    let mut max_edge_sq = 0.0_f64;
    for &[i0, i1, i2] in &mesh.indices {
        let v0 = mesh.vertices[i0 as usize];
        let v1 = mesh.vertices[i1 as usize];
        let v2 = mesh.vertices[i2 as usize];
        let e01 = norm_sq3(sub3(v1, v0));
        let e12 = norm_sq3(sub3(v2, v1));
        let e20 = norm_sq3(sub3(v0, v2));
        let tri_max = e01.max(e12).max(e20);
        if !tri_max.is_finite() {
            return Err(MassError::NonFiniteResult);
        }
        if tri_max > max_edge_sq {
            max_edge_sq = tri_max;
        }
    }

    let triangle_count = mesh.indices.len();
    if max_edge_sq == 0.0 {
        return Err(MassError::TooManyDegenerateTriangles {
            degenerate_count: triangle_count,
            triangle_count,
        });
    }

    let area_thresh = DEGENERATE_AREA_REL_EPS * max_edge_sq;
    let mut degenerate_count = 0usize;
    for &[i0, i1, i2] in &mesh.indices {
        if i0 == i1 || i1 == i2 || i2 == i0 {
            degenerate_count += 1;
            continue;
        }
        let v0 = mesh.vertices[i0 as usize];
        let v1 = mesh.vertices[i1 as usize];
        let v2 = mesh.vertices[i2 as usize];
        let cross_len = norm3(cross3(sub3(v1, v0), sub3(v2, v0)));
        if !cross_len.is_finite() {
            return Err(MassError::NonFiniteResult);
        }
        if cross_len <= area_thresh {
            degenerate_count += 1;
        }
    }

    if (degenerate_count as f64) / (triangle_count as f64) > MAX_DEGENERATE_TRIANGLE_FRACTION {
        return Err(MassError::TooManyDegenerateTriangles {
            degenerate_count,
            triangle_count,
        });
    }

    if !is_closed(mesh) {
        return Err(MassError::NotClosed);
    }

    // Reference point: unweighted average of all triangle corners (keeps shifted coordinates
    // centered inside the mesh hull and avoids overflow even for huge coordinates).
    let inv_corners = 1.0 / (3.0 * triangle_count as f64);
    let mut ref_x = NeumaierSum::default();
    let mut ref_y = NeumaierSum::default();
    let mut ref_z = NeumaierSum::default();
    for &[i0, i1, i2] in &mesh.indices {
        for idx in [i0, i1, i2] {
            let v = mesh.vertices[idx as usize];
            ref_x.add(v[0] * inv_corners);
            ref_y.add(v[1] * inv_corners);
            ref_z.add(v[2] * inv_corners);
        }
    }
    let p_ref = [ref_x.total(), ref_y.total(), ref_z.total()];
    if !is_finite_vec3(p_ref) {
        return Err(MassError::NonFiniteResult);
    }

    // Divergence-theorem tetrahedral integrals relative to `p_ref`:
    //   V = sum D / 6
    //   M1 = sum (D / 24) * (a + b + c)
    //   C_ref[i][j] = sum (D / 120) * (a_i a_j + b_i b_j + c_i c_j + s_i s_j),  s = a + b + c
    let mut det_sum = NeumaierSum::default();
    let mut m1_sum = [NeumaierSum::default(); 3];
    // Symmetric covariance accumulator in packed upper order: xx, yy, zz, xy, xz, yz.
    let mut cov_sum = [NeumaierSum::default(); 6];

    for &[i0, i1, i2] in &mesh.indices {
        let a = sub3(mesh.vertices[i0 as usize], p_ref);
        let b = sub3(mesh.vertices[i1 as usize], p_ref);
        let c = sub3(mesh.vertices[i2 as usize], p_ref);
        let det = dot3(a, cross3(b, c));
        if !det.is_finite() {
            return Err(MassError::NonFiniteResult);
        }
        det_sum.add(det);

        let s = [a[0] + b[0] + c[0], a[1] + b[1] + c[1], a[2] + b[2] + c[2]];
        m1_sum[0].add(det * s[0]);
        m1_sum[1].add(det * s[1]);
        m1_sum[2].add(det * s[2]);

        let c_xx = a[0] * a[0] + b[0] * b[0] + c[0] * c[0] + s[0] * s[0];
        let c_yy = a[1] * a[1] + b[1] * b[1] + c[1] * c[1] + s[1] * s[1];
        let c_zz = a[2] * a[2] + b[2] * b[2] + c[2] * c[2] + s[2] * s[2];
        let c_xy = a[0] * a[1] + b[0] * b[1] + c[0] * c[1] + s[0] * s[1];
        let c_xz = a[0] * a[2] + b[0] * b[2] + c[0] * c[2] + s[0] * s[2];
        let c_yz = a[1] * a[2] + b[1] * b[2] + c[1] * c[2] + s[1] * s[2];

        cov_sum[0].add(det * c_xx);
        cov_sum[1].add(det * c_yy);
        cov_sum[2].add(det * c_zz);
        cov_sum[3].add(det * c_xy);
        cov_sum[4].add(det * c_xz);
        cov_sum[5].add(det * c_yz);
    }

    let volume = det_sum.total() / 6.0;
    let char_len = max_edge_sq.sqrt();
    let char_vol = char_len * char_len * char_len;
    if !volume.is_finite() || !char_vol.is_finite() {
        return Err(MassError::NonFiniteResult);
    }

    let vol_tol = VOLUME_REL_EPS * char_vol;
    if volume < -vol_tol {
        return Err(MassError::InvertedWinding);
    }
    if volume <= vol_tol {
        return Err(MassError::DegenerateVolume);
    }

    let mass = volume * density;
    if !mass.is_finite() || mass <= 0.0 {
        return Err(MassError::NonFiniteResult);
    }

    // Centroid relative to `p_ref` and in world coordinates.
    let com_rel = [
        m1_sum[0].total() / (24.0 * volume),
        m1_sum[1].total() / (24.0 * volume),
        m1_sum[2].total() / (24.0 * volume),
    ];
    let centroid = add3(p_ref, com_rel);
    if !is_finite_vec3(com_rel) || !is_finite_vec3(centroid) {
        return Err(MassError::NonFiniteResult);
    }

    // Parallel-axis shift of the geometric covariance matrix from `p_ref` to `centroid`:
    //   C_com = C_ref - V * com_rel * com_rel^T
    let c_xx = cov_sum[0].total() / 120.0 - volume * com_rel[0] * com_rel[0];
    let c_yy = cov_sum[1].total() / 120.0 - volume * com_rel[1] * com_rel[1];
    let c_zz = cov_sum[2].total() / 120.0 - volume * com_rel[2] * com_rel[2];
    let c_xy = cov_sum[3].total() / 120.0 - volume * com_rel[0] * com_rel[1];
    let c_xz = cov_sum[4].total() / 120.0 - volume * com_rel[0] * com_rel[2];
    let c_yz = cov_sum[5].total() / 120.0 - volume * com_rel[1] * com_rel[2];

    // Inertia tensor about centroid: I = density * (tr(C_com) * I_3 - C_com).
    let i_xx = density * (c_yy + c_zz);
    let i_yy = density * (c_xx + c_zz);
    let i_zz = density * (c_xx + c_yy);
    let i_xy = -density * c_xy;
    let i_xz = -density * c_xz;
    let i_yz = -density * c_yz;

    let inertia_about_centroid = [[i_xx, i_xy, i_xz], [i_xy, i_yy, i_yz], [i_xz, i_yz, i_zz]];
    if !is_finite_mat3(inertia_about_centroid) {
        return Err(MassError::NonFiniteResult);
    }

    let (principal_moments, principal_axes) = jacobi_eigen_symmetric(inertia_about_centroid);
    if !is_finite_vec3(principal_moments) || !is_finite_mat3(principal_axes) {
        return Err(MassError::NonFiniteResult);
    }

    // Verify SPD (all eigenvalues strictly positive) and the triangle inequality I_0 + I_1 >= I_2.
    if principal_moments[0] <= 0.0
        || principal_moments[1] <= 0.0
        || principal_moments[2] <= 0.0
        || principal_moments[0] + principal_moments[1]
            < principal_moments[2] * (1.0 - TRIANGLE_INEQ_REL_TOL)
    {
        return Err(MassError::InvalidInertiaTensor);
    }

    Ok(MassProps {
        volume,
        mass,
        centroid,
        inertia_about_centroid,
        principal_moments,
        principal_axes,
    })
}

/// Combines the mass properties of two disjoint rigid fragments using the parallel-axis theorem.
///
/// The combined centroid is mass-weighted and the inertia tensor is computed via the
/// translation-stable reduced-mass formulation
/// `I = I_a + I_b + (m_a * m_b / (m_a + m_b)) * (||d||^2 I_3 - d d^T)` where `d = c_b - c_a`.
/// Principal moments and axes are recomputed via cyclic Jacobi eigen-decomposition.
#[must_use]
pub fn merge(a: &MassProps, b: &MassProps) -> MassProps {
    let volume = a.volume + b.volume;
    let mass = a.mass + b.mass;

    if !mass.is_finite() || mass <= 0.0 {
        return MassProps {
            volume: if volume.is_finite() && volume > 0.0 {
                volume
            } else {
                0.0
            },
            mass: 0.0,
            centroid: [0.0; 3],
            inertia_about_centroid: [[0.0; 3]; 3],
            principal_moments: [0.0; 3],
            principal_axes: identity3(),
        };
    }

    if a.mass <= 0.0 {
        let mut out = *b;
        out.volume = volume;
        return out;
    }
    if b.mass <= 0.0 {
        let mut out = *a;
        out.volume = volume;
        return out;
    }

    // Translation-stable and commutative mass-weighted centroid.
    let centroid = if a.mass == b.mass {
        [
            0.5 * (a.centroid[0] + b.centroid[0]),
            0.5 * (a.centroid[1] + b.centroid[1]),
            0.5 * (a.centroid[2] + b.centroid[2]),
        ]
    } else if a.mass > b.mass {
        let w_b = b.mass / mass;
        [
            a.centroid[0] + w_b * (b.centroid[0] - a.centroid[0]),
            a.centroid[1] + w_b * (b.centroid[1] - a.centroid[1]),
            a.centroid[2] + w_b * (b.centroid[2] - a.centroid[2]),
        ]
    } else {
        let w_a = a.mass / mass;
        [
            b.centroid[0] + w_a * (a.centroid[0] - b.centroid[0]),
            b.centroid[1] + w_a * (a.centroid[1] - b.centroid[1]),
            b.centroid[2] + w_a * (a.centroid[2] - b.centroid[2]),
        ]
    };

    // Reduced-mass parallel-axis shift: exact and manifestly symmetric under a <-> b.
    let delta = sub3(b.centroid, a.centroid);
    let mu = (a.mass * b.mass) / mass;
    let d2 = norm_sq3(delta);

    let sym_a = symmetrize3(a.inertia_about_centroid);
    let sym_b = symmetrize3(b.inertia_about_centroid);

    let i_xx = sym_a[0][0] + sym_b[0][0] + mu * (d2 - delta[0] * delta[0]);
    let i_yy = sym_a[1][1] + sym_b[1][1] + mu * (d2 - delta[1] * delta[1]);
    let i_zz = sym_a[2][2] + sym_b[2][2] + mu * (d2 - delta[2] * delta[2]);
    let i_xy = sym_a[0][1] + sym_b[0][1] - mu * delta[0] * delta[1];
    let i_xz = sym_a[0][2] + sym_b[0][2] - mu * delta[0] * delta[2];
    let i_yz = sym_a[1][2] + sym_b[1][2] - mu * delta[1] * delta[2];

    let inertia_about_centroid = [[i_xx, i_xy, i_xz], [i_xy, i_yy, i_yz], [i_xz, i_yz, i_zz]];

    let (principal_moments, principal_axes) = jacobi_eigen_symmetric(inertia_about_centroid);

    MassProps {
        volume,
        mass,
        centroid,
        inertia_about_centroid,
        principal_moments,
        principal_axes,
    }
}

/// What any number of disjoint fragments weigh together. As [`merge`] one
/// after another, but the principal axes are worked out once, so it stays
/// quick for thousands.
#[must_use]
pub fn merge_all<'a>(parts: impl IntoIterator<Item = &'a MassProps>) -> MassProps {
    let mut parts = parts.into_iter().peekable();
    let Some(first) = parts.next() else {
        return merge(&MASSLESS, &MASSLESS);
    };
    if parts.peek().is_none() {
        return *first;
    }
    // Moments are taken about the first centre, to keep the numbers small.
    let reference = first.centroid;
    let (mut volume, mut mass) = (0.0, 0.0);
    let mut moment = [0.0; 3];
    let mut inertia = [[0.0; 3]; 3];
    for part in std::iter::once(first).chain(parts) {
        volume += part.volume;
        if part.mass <= 0.0 {
            continue;
        }
        mass += part.mass;
        let arm = sub3(part.centroid, reference);
        moment = add3(moment, scale3(arm, part.mass));
        let own = symmetrize3(part.inertia_about_centroid);
        let square = norm_sq3(arm);
        for i in 0..3 {
            for j in 0..3 {
                let shift = if i == j { square } else { 0.0 } - arm[i] * arm[j];
                inertia[i][j] += own[i][j] + part.mass * shift;
            }
        }
    }
    if !(mass.is_finite() && mass > 0.0) {
        let mut none = MASSLESS;
        none.volume = volume;
        return none;
    }
    // And moved back to the centre of the whole.
    let arm = scale3(moment, 1.0 / mass);
    let square = norm_sq3(arm);
    for i in 0..3 {
        for j in 0..3 {
            let shift = if i == j { square } else { 0.0 } - arm[i] * arm[j];
            inertia[i][j] -= mass * shift;
        }
    }
    let (principal_moments, principal_axes) = jacobi_eigen_symmetric(inertia);
    MassProps {
        volume,
        mass,
        centroid: add3(reference, arm),
        inertia_about_centroid: inertia,
        principal_moments,
        principal_axes,
    }
}

const MASSLESS: MassProps = MassProps {
    volume: 0.0,
    mass: 0.0,
    centroid: [0.0; 3],
    inertia_about_centroid: [[0.0; 3]; 3],
    principal_moments: [0.0; 3],
    principal_axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
};

/// Cyclic Jacobi eigen-decomposition of a `3x3` real symmetric matrix (up to [`MAX_JACOBI_SWEEPS`] sweeps).
///
/// Returns `(eigenvalues, eigenvectors)` where `eigenvalues` are sorted ascending and the
/// columns of `eigenvectors` form a right-handed orthonormal basis (`det = +1`).
fn jacobi_eigen_symmetric(matrix: [[f64; 3]; 3]) -> ([f64; 3], [[f64; 3]; 3]) {
    let mut a = symmetrize3(matrix);
    let mut v = identity3();

    let mut frob_sq = 0.0_f64;
    for row in &a {
        for &val in row {
            frob_sq += val * val;
        }
    }
    let scale = frob_sq.sqrt();
    if scale == 0.0 || !scale.is_finite() {
        return ([a[0][0], a[1][1], a[2][2]], v);
    }

    let sweep_tol = 1e-15 * scale;
    let elem_tol = 1e-16 * scale;
    const PAIRS: [(usize, usize, usize); 3] = [(0, 1, 2), (0, 2, 1), (1, 2, 0)];

    for _ in 0..MAX_JACOBI_SWEEPS {
        let off_max = a[0][1].abs().max(a[0][2].abs()).max(a[1][2].abs());
        if off_max <= sweep_tol {
            break;
        }

        for &(p, q, r) in &PAIRS {
            let apq = a[p][q];
            if apq.abs() <= elem_tol {
                continue;
            }
            let app = a[p][p];
            let aqq = a[q][q];
            let tau = (aqq - app) / (2.0 * apq);
            let t = if tau >= 0.0 {
                1.0 / (tau + (tau * tau + 1.0).sqrt())
            } else {
                -1.0 / (-tau + (tau * tau + 1.0).sqrt())
            };
            let c = 1.0 / (t * t + 1.0).sqrt();
            let s = t * c;

            a[p][p] = app - t * apq;
            a[q][q] = aqq + t * apq;
            a[p][q] = 0.0;
            a[q][p] = 0.0;

            let arp = a[r][p];
            let arq = a[r][q];
            let new_arp = c * arp - s * arq;
            let new_arq = s * arp + c * arq;
            a[r][p] = new_arp;
            a[p][r] = new_arp;
            a[r][q] = new_arq;
            a[q][r] = new_arq;

            for row in &mut v {
                let vip = row[p];
                let viq = row[q];
                row[p] = c * vip - s * viq;
                row[q] = s * vip + c * viq;
            }
        }
    }

    // Sort eigenpairs ascending by eigenvalue using deterministic total order.
    let raw_evals = [a[0][0], a[1][1], a[2][2]];
    let mut order = [0usize, 1, 2];
    order.sort_by(|&i, &j| raw_evals[i].total_cmp(&raw_evals[j]));

    let sorted_evals = [
        raw_evals[order[0]],
        raw_evals[order[1]],
        raw_evals[order[2]],
    ];

    let col = |k: usize| [v[0][k], v[1][k], v[2][k]];
    let raw_e0 = col(order[0]);
    let raw_e1 = col(order[1]);

    // Polish orthonormality and enforce a strictly right-handed basis (e2 = e0 x e1, det = +1).
    let e0 = normalize_or(raw_e0, [1.0, 0.0, 0.0]);
    let proj = dot3(raw_e1, e0);
    let orth_e1 = sub3(raw_e1, scale3(e0, proj));
    let fallback_e1 = if e0[0].abs() < 0.9 {
        normalize_or(cross3(e0, [1.0, 0.0, 0.0]), [0.0, 1.0, 0.0])
    } else {
        normalize_or(cross3(e0, [0.0, 1.0, 0.0]), [0.0, 0.0, 1.0])
    };
    let e1 = normalize_or(orth_e1, fallback_e1);
    let e2 = normalize_or(cross3(e0, e1), [0.0, 0.0, 1.0]);

    let axes = [
        [e0[0], e1[0], e2[0]],
        [e0[1], e1[1], e2[1]],
        [e0[2], e1[2], e2[2]],
    ];

    (sorted_evals, axes)
}

/// Neumaier compensated floating-point accumulator for deterministic, low-drift summation.
#[derive(Debug, Default, Clone, Copy)]
struct NeumaierSum {
    sum: f64,
    comp: f64,
}

impl NeumaierSum {
    #[inline]
    fn add(&mut self, value: f64) {
        let t = self.sum + value;
        if self.sum.abs() >= value.abs() {
            self.comp += (self.sum - t) + value;
        } else {
            self.comp += (value - t) + self.sum;
        }
        self.sum = t;
    }

    #[inline]
    fn total(self) -> f64 {
        self.sum + self.comp
    }
}

#[inline]
fn identity3() -> [[f64; 3]; 3] {
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
}

#[inline]
fn symmetrize3(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let m01 = 0.5 * (m[0][1] + m[1][0]);
    let m02 = 0.5 * (m[0][2] + m[2][0]);
    let m12 = 0.5 * (m[1][2] + m[2][1]);
    [
        [m[0][0], m01, m02],
        [m01, m[1][1], m12],
        [m02, m12, m[2][2]],
    ]
}

#[inline]
fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale3(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn norm_sq3(a: [f64; 3]) -> f64 {
    dot3(a, a)
}

#[inline]
fn norm3(a: [f64; 3]) -> f64 {
    norm_sq3(a).sqrt()
}

#[inline]
fn normalize_or(a: [f64; 3], fallback: [f64; 3]) -> [f64; 3] {
    let n = norm3(a);
    if n > 1e-15 && n.is_finite() {
        scale3(a, 1.0 / n)
    } else {
        fallback
    }
}

#[inline]
fn is_finite_vec3(v: [f64; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn is_finite_mat3(m: [[f64; 3]; 3]) -> bool {
    is_finite_vec3(m[0]) && is_finite_vec3(m[1]) && is_finite_vec3(m[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_merged_at_once_weigh_what_they_do_one_by_one() {
        let parts: Vec<MassProps> = (0..40)
            .map(|i| {
                let t = f64::from(i);
                MassProps {
                    volume: 0.1 + 0.01 * t,
                    mass: 200.0 + 7.0 * t,
                    centroid: [100.0 + t.sin(), 0.3 * t, -t.cos()],
                    inertia_about_centroid: [[3.0, 0.2, 0.1], [0.2, 4.0, 0.3], [0.1, 0.3, 5.0]],
                    principal_moments: [0.0; 3],
                    principal_axes: identity3(),
                }
            })
            .collect();
        let at_once = merge_all(&parts);
        let by_one = parts[1..].iter().fold(parts[0], |sum, p| merge(&sum, p));
        let near = |a: f64, b: f64| assert!((a - b).abs() <= 1e-9 * b.abs().max(1.0), "{a} {b}");
        near(at_once.volume, by_one.volume);
        near(at_once.mass, by_one.mass);
        for i in 0..3 {
            near(at_once.centroid[i], by_one.centroid[i]);
            near(at_once.principal_moments[i], by_one.principal_moments[i]);
            for j in 0..3 {
                near(
                    at_once.inertia_about_centroid[i][j],
                    by_one.inertia_about_centroid[i][j],
                );
            }
        }
        assert_eq!(merge_all(&parts[3..4]), parts[3]);
    }
}

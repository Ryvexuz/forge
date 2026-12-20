//! Triangle quality metrics and mesh quality reporting.
//!
//! Pure `std`, deterministic across platforms, zero `unsafe`, and fail-closed on non-finite
//! coordinates, out-of-bounds indices, and empty meshes.
//!
//! - [`triangle_quality`] computes area, minimum and maximum interior angles in degrees,
//!   aspect ratio `l_max / (2√3 · r_in)`, radius ratio `2 · r_in / R_circ ∈ [0, 1]`, and
//!   edge ratio `l_max / l_min`.
//! - [`is_degenerate`] classifies a [`TriQuality`] as degenerate against an area threshold.
//! - [`mesh_report`] aggregates quality statistics, degenerate counts, worst triangle index
//!   (tie-broken toward the lowest index), and a 10-bin `[0, 1]` radius-ratio histogram.

use std::fmt;

/// Area threshold at or below which a triangle is treated as degenerate.
const DEGENERATE_AREA_THRESHOLD: f64 = 1e-300;

/// Relative sine threshold at the largest-angle vertex below which vertices are collinear.
const COLLINEAR_SIN_TOL: f64 = 1e-15;

/// Geometric quality metrics for a single 3D triangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TriQuality {
    /// Triangle area `>= 0.0`.
    pub area: f64,
    /// Smallest interior angle in degrees, in `[0.0, 60.0]` for valid triangles.
    pub min_angle_deg: f64,
    /// Largest interior angle in degrees, in `[60.0, 180.0]` for valid triangles.
    pub max_angle_deg: f64,
    /// Aspect ratio `longest_edge / (2√3 · inradius)` (`1.0` for equilateral, `+∞` for degenerate).
    pub aspect_ratio: f64,
    /// Radius ratio `2 · inradius / circumradius` in `[0.0, 1.0]` (`1.0` for equilateral, `0.0` for degenerate).
    pub radius_ratio: f64,
    /// Ratio `longest_edge / shortest_edge` (`>= 1.0`, or `+∞` when any edge has length `0`).
    pub edge_ratio: f64,
}

/// Aggregated triangle quality statistics for an indexed triangle mesh.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QualityReport {
    /// Total number of triangles evaluated.
    pub count: usize,
    /// Number of triangles classified as degenerate by [`is_degenerate`].
    pub degenerate: usize,
    /// Minimum `radius_ratio` across all triangles in the mesh.
    pub min_radius_ratio: f64,
    /// Arithmetic mean of `radius_ratio` across all triangles in the mesh.
    pub mean_radius_ratio: f64,
    /// Index of the triangle with the lowest `radius_ratio` (lowest index wins ties).
    pub worst_index: Option<usize>,
    /// Counts of triangles binned by `radius_ratio` into 10 equal intervals over `[0.0, 1.0]`.
    pub histogram: [usize; 10],
}

/// Errors returned by [`triangle_quality`] and [`mesh_report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityError {
    /// A vertex coordinate (or derived geometric magnitude) is `NaN` or infinite.
    NonFinite {
        /// Vertex index (`0..=2` in [`triangle_quality`], position index in [`mesh_report`]).
        index: usize,
    },
    /// Triangle `tri` references a vertex index outside `positions`.
    IndexOutOfBounds {
        /// Triangle index in `tris`.
        tri: usize,
    },
    /// Mesh contains no triangles.
    EmptyMesh,
}

impl fmt::Display for QualityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite { index } => write!(f, "non-finite vertex coordinate at index {index}"),
            Self::IndexOutOfBounds { tri } => {
                write!(f, "triangle {tri} references an out-of-bounds vertex index")
            }
            Self::EmptyMesh => write!(f, "mesh contains no triangles"),
        }
    }
}

impl std::error::Error for QualityError {}

#[inline]
fn is_finite_v3(v: [f64; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn neg(v: [f64; 3]) -> [f64; 3] {
    [-v[0], -v[1], -v[2]]
}

#[inline]
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Overflow- and underflow-safe Euclidean norm of a 3D vector.
#[inline]
fn vec_len(v: [f64; 3]) -> f64 {
    let m = v[0].abs().max(v[1].abs()).max(v[2].abs());
    if m == 0.0 || !m.is_finite() {
        return m;
    }
    let x = v[0] / m;
    let y = v[1] / m;
    let z = v[2] / m;
    m * (x * x + y * y + z * z).sqrt()
}

/// Unit vector in the direction of `v`, given precomputed positive finite `len`.
#[inline]
fn unit_with_len(v: [f64; 3], len: f64) -> [f64; 3] {
    [v[0] / len, v[1] / len, v[2] / len]
}

/// Numerically stable angle in degrees between two unit vectors via Kahan's formula:
/// `2 * atan2(|u - v|, |u + v|)`.
#[inline]
fn unit_angle_deg(u: [f64; 3], v: [f64; 3]) -> f64 {
    let diff = vec_len(sub(u, v));
    let sum = vec_len(add(u, v));
    (2.0 * diff.atan2(sum)).to_degrees()
}

#[inline]
fn max_coord_abs(v: [f64; 3]) -> f64 {
    v[0].abs().max(v[1].abs()).max(v[2].abs())
}

/// Index (0, 1, or 2) of the vertex with the largest coordinate magnitude.
fn largest_vertex_index(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> usize {
    let ma = max_coord_abs(a);
    let mb = max_coord_abs(b);
    let mc = max_coord_abs(c);
    if ma >= mb && ma >= mc {
        0
    } else if mb >= mc {
        1
    } else {
        2
    }
}

/// Compute geometric quality metrics for the 3D triangle `(a, b, c)`.
///
/// Degenerate triangles (`area <= 1e-300`, collinear vertices, or coincident vertices) return
/// `Ok` with `radius_ratio = 0.0`, `aspect_ratio = f64::INFINITY`, robust angles (`0.0`/`180.0`
/// when collinear or coincident), and no `NaN` values.
///
/// Fails closed with [`QualityError::NonFinite`] if any vertex coordinate is non-finite or if
/// derived edge lengths / area overflow `f64`.
pub fn triangle_quality(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> Result<TriQuality, QualityError> {
    if !is_finite_v3(a) {
        return Err(QualityError::NonFinite { index: 0 });
    }
    if !is_finite_v3(b) {
        return Err(QualityError::NonFinite { index: 1 });
    }
    if !is_finite_v3(c) {
        return Err(QualityError::NonFinite { index: 2 });
    }

    let ab = sub(b, a);
    let bc = sub(c, b);
    let ca = sub(a, c);
    if !is_finite_v3(ab) || !is_finite_v3(bc) || !is_finite_v3(ca) {
        return Err(QualityError::NonFinite {
            index: largest_vertex_index(a, b, c),
        });
    }

    // Side lengths opposite vertices A, B, C respectively.
    let la = vec_len(bc);
    let lb = vec_len(ca);
    let lc = vec_len(ab);
    if !la.is_finite() || !lb.is_finite() || !lc.is_finite() {
        return Err(QualityError::NonFinite {
            index: largest_vertex_index(a, b, c),
        });
    }

    let l_min = la.min(lb).min(lc);
    let l_max = la.max(lb).max(lc);

    // Coincident vertices: at least one edge has zero length.
    if l_min == 0.0 {
        return Ok(TriQuality {
            area: 0.0,
            min_angle_deg: 0.0,
            max_angle_deg: 180.0,
            aspect_ratio: f64::INFINITY,
            radius_ratio: 0.0,
            edge_ratio: f64::INFINITY,
        });
    }

    let ab_hat = unit_with_len(ab, lc);
    let bc_hat = unit_with_len(bc, la);
    let ca_hat = unit_with_len(ca, lb);

    // Pick the vertex opposite the longest edge so the two incident edges are the shortest pair.
    // The angle gamma between them is the largest interior angle (>= 60 deg), which avoids
    // catastrophic cancellation on needle triangles and cleanly identifies collinearity via
    // sin(gamma) -> 0.
    let (lu, lv, u_hat, v_hat) = if la >= lb && la >= lc {
        (lc, lb, ab_hat, neg(ca_hat))
    } else if lb >= la && lb >= lc {
        (lc, la, neg(ab_hat), bc_hat)
    } else {
        (lb, la, ca_hat, neg(bc_hat))
    };

    let sin_gamma = vec_len(cross(u_hat, v_hat)).min(1.0);
    let edge_ratio = (l_max / l_min).max(1.0);

    // Collinear vertices: largest angle is 180 deg, remaining two are 0 deg.
    if sin_gamma <= COLLINEAR_SIN_TOL {
        return Ok(TriQuality {
            area: 0.0,
            min_angle_deg: 0.0,
            max_angle_deg: 180.0,
            aspect_ratio: f64::INFINITY,
            radius_ratio: 0.0,
            edge_ratio,
        });
    }

    let area = 0.5 * (lu * sin_gamma) * lv;
    if !area.is_finite() {
        return Err(QualityError::NonFinite {
            index: largest_vertex_index(a, b, c),
        });
    }

    let angle_a = unit_angle_deg(ab_hat, neg(ca_hat));
    let angle_b = unit_angle_deg(bc_hat, neg(ab_hat));
    let angle_c = unit_angle_deg(ca_hat, neg(bc_hat));
    let min_angle_deg = angle_a.min(angle_b).min(angle_c);
    let max_angle_deg = angle_a.max(angle_b).max(angle_c);

    if area <= DEGENERATE_AREA_THRESHOLD {
        return Ok(TriQuality {
            area,
            min_angle_deg,
            max_angle_deg,
            aspect_ratio: f64::INFINITY,
            radius_ratio: 0.0,
            edge_ratio,
        });
    }

    // Scale-invariant Law-of-Sines formulation:
    //   su = lu / l_max, sv = lv / l_max, sp = su + sv + 1
    //   r_in / l_max  = (su * sv * sin_gamma) / sp
    //   R_circ / l_max = 1 / (2 * sin_gamma)
    //   radius_ratio  = 2 * r_in / R_circ = 4 * su * sv * sin_gamma^2 / sp
    //   aspect_ratio  = l_max / (2 * sqrt(3) * r_in) = sp / (2 * sqrt(3) * su * sv * sin_gamma)
    let su = lu / l_max;
    let sv = lv / l_max;
    let sp = su + sv + 1.0;

    let radius_ratio = (4.0 * su * sv * (sin_gamma * sin_gamma) / sp).clamp(0.0, 1.0);
    let denom = 2.0 * 3.0_f64.sqrt() * su * sv * sin_gamma;
    let aspect_ratio = if denom > 0.0 {
        (sp / denom).max(1.0)
    } else {
        f64::INFINITY
    };

    Ok(TriQuality {
        area,
        min_angle_deg,
        max_angle_deg,
        aspect_ratio,
        radius_ratio,
        edge_ratio,
    })
}

/// Returns `true` if `q` represents a degenerate triangle under area threshold `eps_area`.
///
/// Fails closed: non-finite `q.area`, non-finite `eps_area`, `q.area <= eps_area`,
/// `q.radius_ratio <= 0.0`, or non-finite `q.aspect_ratio` all report degenerate.
pub fn is_degenerate(q: &TriQuality, eps_area: f64) -> bool {
    !q.area.is_finite()
        || !eps_area.is_finite()
        || q.area <= eps_area
        || !q.radius_ratio.is_finite()
        || q.radius_ratio <= 0.0
        || !q.aspect_ratio.is_finite()
}

/// Map `radius_ratio` in `[0.0, 1.0]` to one of 10 equal histogram bins `0..10`.
#[inline]
fn histogram_bin(radius_ratio: f64) -> usize {
    if !radius_ratio.is_finite() || radius_ratio <= 0.0 {
        return 0;
    }
    if radius_ratio >= 1.0 {
        return 9;
    }
    ((radius_ratio * 10.0).floor() as usize).min(9)
}

/// Evaluate triangle quality across an indexed triangle mesh and build a [`QualityReport`].
///
/// Validation is fail-closed:
/// - Empty `tris` returns [`QualityError::EmptyMesh`].
/// - Any non-finite vertex in `positions` returns [`QualityError::NonFinite`] with its vertex index.
/// - Any triangle referencing a vertex index `>= positions.len()` returns
///   [`QualityError::IndexOutOfBounds`] with the triangle index.
///
/// The histogram partitions `radius_ratio ∈ [0, 1]` into 10 equal bins (`[0.0, 0.1)`, ...,
/// `[0.9, 1.0]`). Ties for [`QualityReport::worst_index`] are broken in favor of the lowest
/// triangle index.
pub fn mesh_report(
    positions: &[[f64; 3]],
    tris: &[[u32; 3]],
    eps_area: f64,
) -> Result<QualityReport, QualityError> {
    if tris.is_empty() {
        return Err(QualityError::EmptyMesh);
    }

    for (index, &pos) in positions.iter().enumerate() {
        if !is_finite_v3(pos) {
            return Err(QualityError::NonFinite { index });
        }
    }

    let n_verts = positions.len();
    for (tri_idx, tri) in tris.iter().enumerate() {
        if (tri[0] as usize) >= n_verts
            || (tri[1] as usize) >= n_verts
            || (tri[2] as usize) >= n_verts
        {
            return Err(QualityError::IndexOutOfBounds { tri: tri_idx });
        }
    }

    let mut degenerate = 0usize;
    let mut min_radius_ratio = f64::INFINITY;
    let mut worst_index: Option<usize> = None;
    let mut histogram = [0usize; 10];

    // Neumaier compensated summation for accurate deterministic mean on large meshes.
    let mut sum = 0.0_f64;
    let mut comp = 0.0_f64;

    for (tri_idx, &tri) in tris.iter().enumerate() {
        let a = positions[tri[0] as usize];
        let b = positions[tri[1] as usize];
        let c = positions[tri[2] as usize];

        let q = match triangle_quality(a, b, c) {
            Ok(q) => q,
            Err(QualityError::NonFinite { index: local }) => {
                return Err(QualityError::NonFinite {
                    index: tri[local] as usize,
                });
            }
            Err(e) => return Err(e),
        };

        if is_degenerate(&q, eps_area) {
            degenerate += 1;
        }

        if worst_index.is_none() || q.radius_ratio < min_radius_ratio {
            min_radius_ratio = q.radius_ratio;
            worst_index = Some(tri_idx);
        }

        let t = sum + q.radius_ratio;
        if sum.abs() >= q.radius_ratio.abs() {
            comp += (sum - t) + q.radius_ratio;
        } else {
            comp += (q.radius_ratio - t) + sum;
        }
        sum = t;

        histogram[histogram_bin(q.radius_ratio)] += 1;
    }

    let count = tris.len();
    let mean_radius_ratio = ((sum + comp) / count as f64).clamp(0.0, 1.0);

    Ok(QualityReport {
        count,
        degenerate,
        min_radius_ratio,
        mean_radius_ratio,
        worst_index,
        histogram,
    })
}

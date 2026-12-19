//! Stress recovery, Zienkiewicz-Zhu (ZZ) a posteriori error estimation,
//! tetrahedral mesh quality metrics, and Dörfler adaptive refinement marking.
//!
//! All stress inputs and outputs use the crate's 6-component Voigt stress ordering
//! `[xx, yy, zz, xy, yz, zx]` matching
//! [`crate::elasticity::TetElasticSolution::element_stress_pa`] and
//! [`crate::elasticity::von_mises`].

use crate::elasticity::ElasticMaterial;
use crate::mesh::{MeshError, TetMesh, tet_det6};
use std::fmt;

/// Errors returned by stress recovery, error estimation, quality, and marking routines.
#[derive(Debug, Clone, PartialEq)]
pub enum RecoveryError {
    /// The input mesh failed [`TetMesh::validate`].
    Mesh(MeshError),
    /// `element_stress.len()` does not equal `mesh.tets.len()`.
    ElementStressLengthMismatch { expected: usize, got: usize },
    /// Element stress at `element` contains a NaN or infinite component.
    NonFiniteStress { element: usize },
    /// `materials` slice is empty.
    EmptyMaterials,
    /// `materials[material]` has invalid Young's modulus, Poisson's ratio, or thermal expansion.
    InvalidMaterial { material: usize },
    /// `element_material.len()` does not equal `mesh.tets.len()`.
    ElementMaterialLengthMismatch { expected: usize, got: usize },
    /// `element_material[element]` is out of bounds for `materials`.
    MaterialIndexOutOfRange {
        element: usize,
        material: usize,
        num_materials: usize,
    },
    /// Dörfler marking parameter `theta` is not finite or not in `(0.0, 1.0]`.
    InvalidTheta { theta: f64 },
    /// Squared element error indicator at `element` is non-finite or negative.
    InvalidElementError { element: usize, value: f64 },
    /// `qualities` slice passed to [`quality_summary`] is empty.
    EmptyQualityInput,
    /// `qualities[element]` passed to [`quality_summary`] contains non-finite or out-of-range metrics.
    InvalidQualityMetric { element: usize },
    /// An intermediate or output quantity overflowed to a non-finite value.
    NonFiniteResult,
}

impl fmt::Display for RecoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mesh(e) => write!(f, "invalid mesh: {e}"),
            Self::ElementStressLengthMismatch { expected, got } => write!(
                f,
                "element stress length mismatch: expected {expected} (one per tet), got {got}"
            ),
            Self::NonFiniteStress { element } => {
                write!(f, "element {element} has a non-finite stress component")
            }
            Self::EmptyMaterials => write!(f, "materials slice must not be empty"),
            Self::InvalidMaterial { material } => {
                write!(f, "material {material} has invalid elastic parameters")
            }
            Self::ElementMaterialLengthMismatch { expected, got } => write!(
                f,
                "element material length mismatch: expected {expected} (one per tet), got {got}"
            ),
            Self::MaterialIndexOutOfRange {
                element,
                material,
                num_materials,
            } => write!(
                f,
                "element {element} references material index {material} out of range (len {num_materials})"
            ),
            Self::InvalidTheta { theta } => {
                write!(f, "Dörfler marking theta must be in (0, 1], got {theta}")
            }
            Self::InvalidElementError { element, value } => write!(
                f,
                "element {element} error indicator must be finite and non-negative, got {value}"
            ),
            Self::EmptyQualityInput => write!(f, "quality slice must not be empty"),
            Self::InvalidQualityMetric { element } => {
                write!(
                    f,
                    "element {element} has invalid or out-of-range quality metrics"
                )
            }
            Self::NonFiniteResult => write!(f, "computation produced a non-finite result"),
        }
    }
}

impl std::error::Error for RecoveryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Mesh(e) => Some(e),
            _ => None,
        }
    }
}

impl From<MeshError> for RecoveryError {
    fn from(err: MeshError) -> Self {
        Self::Mesh(err)
    }
}

/// Zienkiewicz-Zhu a posteriori energy-norm error estimate for a linear tetrahedral mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct ZzErrorReport {
    /// Per-element squared energy-norm error
    /// `‖e_K‖²_E = ∫_K (σ* - σ_h)ᵀ C⁻¹ (σ* - σ_h) dV`, integrated exactly by the
    /// 4-point symmetric Tet4 Gauss quadrature rule.
    pub element_error_sq: Vec<f64>,
    /// Global estimated squared energy norm `‖σ_h‖²_E + Σ_K ‖e_K‖²_E` (Galerkin-orthogonality
    /// form of Zienkiewicz & Zhu 1987).
    pub energy_norm_sq: f64,
    /// Global relative error indicator `sqrt(Σ_K ‖e_K‖²_E / energy_norm_sq)`, in `[0.0, 1.0]`.
    /// Returns `0.0` when `energy_norm_sq == 0.0` (uniform zero stress).
    pub global_relative_error: f64,
}

/// Geometric shape quality metrics for a single tetrahedron.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TetQuality {
    /// Normalized inradius-to-circumradius ratio `3 * r_in / r_circ`, in `(0.0, 1.0]`.
    /// Equals `1.0` for a regular tetrahedron and approaches `0.0` (`< 0.05`) for slivers.
    pub radius_ratio: f64,
    /// Ratio of longest edge length to shortest edge length `l_max / l_min`, `>= 1.0`.
    /// Equals `1.0` for a regular tetrahedron.
    pub edge_ratio: f64,
    /// Minimum interior dihedral angle among the 6 edges, in degrees (`~70.5288°` for regular).
    pub min_dihedral_deg: f64,
    /// Maximum interior dihedral angle among the 6 edges, in degrees (`~70.5288°` for regular).
    pub max_dihedral_deg: f64,
}

/// Aggregate quality statistics and radius-ratio histogram across a tetrahedral mesh.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshQualitySummary {
    /// Number of tetrahedra summarized.
    pub count: usize,
    /// Minimum `radius_ratio` across all tetrahedra (worst element).
    pub min_radius_ratio: f64,
    /// Arithmetic mean of `radius_ratio` across all tetrahedra.
    pub mean_radius_ratio: f64,
    /// Maximum `edge_ratio` across all tetrahedra (worst element).
    pub max_edge_ratio: f64,
    /// Arithmetic mean of `edge_ratio` across all tetrahedra.
    pub mean_edge_ratio: f64,
    /// Minimum interior dihedral angle across all tetrahedra, degrees.
    pub min_dihedral_deg: f64,
    /// Maximum interior dihedral angle across all tetrahedra, degrees.
    pub max_dihedral_deg: f64,
    /// 10-bin histogram of `radius_ratio` over `[0.0, 1.0]` with bin width `0.1`:
    /// bin `k` (`0..9`) covers `[0.1 * k, 0.1 * (k + 1))` and bin `9` covers `[0.9, 1.0]`
    /// (inclusive of `1.0`). The sum of all bins equals `count`.
    pub radius_ratio_histogram: [usize; 10],
}

fn validate_material(material: usize, mat: &ElasticMaterial) -> Result<(), RecoveryError> {
    if !mat.youngs_pa.is_finite()
        || mat.youngs_pa <= 0.0
        || !mat.poisson.is_finite()
        || !(-0.9..0.499).contains(&mat.poisson)
        || !mat.alpha_per_k.is_finite()
    {
        return Err(RecoveryError::InvalidMaterial { material });
    }
    Ok(())
}

/// Stress-space energy density `σᵀ C⁻¹ σ` for isotropic `(E, ν)` in Voigt order
/// `[xx, yy, zz, xy, yz, zx]` with engineering shear compliance `2(1 + ν) / E`.
///
/// Evaluated in deviatoric + hydrostatic form so the result is algebraically identical to
/// `σᵀ C⁻¹ σ` and guaranteed non-negative even as `ν -> 0.5`.
#[inline]
fn compliance_energy_density(sigma: &[f64; 6], youngs_pa: f64, poisson: f64) -> f64 {
    let [xx, yy, zz, xy, yz, zx] = *sigma;
    let p = (xx + yy + zz) / 3.0;
    let sx = xx - p;
    let sy = yy - p;
    let sz = zz - p;
    let dev_sq = sx * sx + sy * sy + sz * sz + 2.0 * (xy * xy + yz * yz + zx * zx);
    let dev_term = ((1.0 + poisson) / youngs_pa) * dev_sq;
    let vol_term = (3.0 * (1.0 - 2.0 * poisson) / youngs_pa) * (p * p);
    dev_term + vol_term
}

/// Internal volume-weighted nodal stress recovery assuming `mesh.validate()` has succeeded.
fn recover_nodal_stress_validated(
    mesh: &TetMesh,
    element_stress: &[[f64; 6]],
) -> Result<(Vec<[f64; 6]>, Vec<f64>), RecoveryError> {
    if element_stress.len() != mesh.tets.len() {
        return Err(RecoveryError::ElementStressLengthMismatch {
            expected: mesh.tets.len(),
            got: element_stress.len(),
        });
    }
    for (element, s) in element_stress.iter().enumerate() {
        if !s.iter().all(|v| v.is_finite()) {
            return Err(RecoveryError::NonFiniteStress { element });
        }
    }

    let mut volumes = Vec::with_capacity(mesh.tets.len());
    let mut max_vol = 0.0_f64;
    for &tet in &mesh.tets {
        let vol = tet_det6(&mesh.nodes, tet) / 6.0;
        if !vol.is_finite() || vol <= 0.0 {
            return Err(RecoveryError::NonFiniteResult);
        }
        max_vol = max_vol.max(vol);
        volumes.push(vol);
    }

    let n_nodes = mesh.nodes.len();
    let mut weighted_sum = vec![[0.0_f64; 6]; n_nodes];
    let mut weight_total = vec![0.0_f64; n_nodes];

    for ((&tet, &vol), sigma) in mesh.tets.iter().zip(&volumes).zip(element_stress) {
        // Scale weights into (0, 1] so extremely small or large meshes do not underflow/overflow.
        let w = vol / max_vol;
        for &node in &tet {
            weight_total[node] += w;
            let acc = &mut weighted_sum[node];
            for c in 0..6 {
                acc[c] += w * sigma[c];
            }
        }
    }

    let mut nodal = Vec::with_capacity(n_nodes);
    for (acc, &wt) in weighted_sum.iter().zip(&weight_total) {
        if !wt.is_finite() || wt <= 0.0 {
            return Err(RecoveryError::NonFiniteResult);
        }
        let mut s = [0.0_f64; 6];
        for c in 0..6 {
            let val = acc[c] / wt;
            if !val.is_finite() {
                return Err(RecoveryError::NonFiniteResult);
            }
            s[c] = val;
        }
        nodal.push(s);
    }

    Ok((nodal, volumes))
}

/// Recovers continuous nodal Cauchy stresses from constant per-element Tet4 stresses
/// by volume-weighted nodal averaging.
///
/// For each vertex `i`, the recovered stress is
/// `σ*_i = (Σ_{K ∋ i} V_K σ_K) / (Σ_{K ∋ i} V_K)`.
///
/// Validates `mesh` via [`TetMesh::validate`] (which rejects empty meshes, degenerate or
/// inverted tetrahedra, non-manifold boundaries, and unreferenced nodes), checks that
/// `element_stress.len() == mesh.tets.len()`, and verifies that all stress components are
/// finite.
pub fn recover_nodal_stress(
    mesh: &TetMesh,
    element_stress: &[[f64; 6]],
) -> Result<Vec<[f64; 6]>, RecoveryError> {
    mesh.validate()?;
    let (nodal, _) = recover_nodal_stress_validated(mesh, element_stress)?;
    Ok(nodal)
}

/// Computes the Zienkiewicz-Zhu a posteriori energy-norm error estimate on a linear
/// tetrahedral mesh from piecewise-constant element stresses `element_stress` (Voigt
/// `[xx, yy, zz, xy, yz, zx]`).
///
/// Steps:
/// 1. Recovers continuous nodal stress `σ*` by volume-weighted averaging
///    (see [`recover_nodal_stress`]).
/// 2. Evaluates `e(x) = σ*(x) - σ_h` by linear Tet4 shape-function interpolation at the
///    4-point symmetric Gauss quadrature rule (exact for degree-2 polynomials, hence exact
///    for `e(x)ᵀ C⁻¹ e(x)`).
/// 3. Integrates `‖e_K‖²_E = ∫_K (σ* - σ_h)ᵀ C⁻¹ (σ* - σ_h) dV` per element using the
///    isotropic compliance `C⁻¹` of `materials[element_material[K]]`.
/// 4. Computes `energy_norm_sq = ‖σ_h‖²_E + Σ_K ‖e_K‖²_E` and
///    `global_relative_error = sqrt(Σ_K ‖e_K‖²_E / energy_norm_sq)` (or `0.0` if
///    `energy_norm_sq == 0.0`).
pub fn zz_error_estimate(
    mesh: &TetMesh,
    materials: &[ElasticMaterial],
    element_material: &[usize],
    element_stress: &[[f64; 6]],
) -> Result<ZzErrorReport, RecoveryError> {
    mesh.validate()?;
    if materials.is_empty() {
        return Err(RecoveryError::EmptyMaterials);
    }
    for (idx, mat) in materials.iter().enumerate() {
        validate_material(idx, mat)?;
    }
    if element_material.len() != mesh.tets.len() {
        return Err(RecoveryError::ElementMaterialLengthMismatch {
            expected: mesh.tets.len(),
            got: element_material.len(),
        });
    }
    for (element, &mat_idx) in element_material.iter().enumerate() {
        if mat_idx >= materials.len() {
            return Err(RecoveryError::MaterialIndexOutOfRange {
                element,
                material: mat_idx,
                num_materials: materials.len(),
            });
        }
    }

    let (nodal_stress, volumes) = recover_nodal_stress_validated(mesh, element_stress)?;

    // 4-point symmetric Gauss quadrature rule on a tetrahedron (exact for degree <= 2).
    // alpha = (5 + 3*sqrt(5)) / 20, beta = (5 - sqrt(5)) / 20, equal weights 1/4.
    let sqrt5 = 5.0_f64.sqrt();
    let alpha = (5.0 + 3.0 * sqrt5) / 20.0;
    let beta = (5.0 - sqrt5) / 20.0;
    let quad_bary = [
        [alpha, beta, beta, beta],
        [beta, alpha, beta, beta],
        [beta, beta, alpha, beta],
        [beta, beta, beta, alpha],
    ];

    let mut element_error_sq = Vec::with_capacity(mesh.tets.len());
    let mut total_error_sq = 0.0_f64;
    let mut sigma_h_energy_sq = 0.0_f64;

    for (((&tet, &vol), &mat_idx), sigma_h) in mesh
        .tets
        .iter()
        .zip(&volumes)
        .zip(element_material)
        .zip(element_stress)
    {
        let mat = &materials[mat_idx];
        let s_nodes = [
            nodal_stress[tet[0]],
            nodal_stress[tet[1]],
            nodal_stress[tet[2]],
            nodal_stress[tet[3]],
        ];

        let mut quad_sum = 0.0_f64;
        for bary in &quad_bary {
            let mut diff = [0.0_f64; 6];
            for c in 0..6 {
                let s_star = bary[0] * s_nodes[0][c]
                    + bary[1] * s_nodes[1][c]
                    + bary[2] * s_nodes[2][c]
                    + bary[3] * s_nodes[3][c];
                diff[c] = s_star - sigma_h[c];
            }
            quad_sum += compliance_energy_density(&diff, mat.youngs_pa, mat.poisson);
        }

        let err_sq = 0.25 * vol * quad_sum;
        let h_energy_sq = vol * compliance_energy_density(sigma_h, mat.youngs_pa, mat.poisson);
        if !err_sq.is_finite() || !h_energy_sq.is_finite() {
            return Err(RecoveryError::NonFiniteResult);
        }
        element_error_sq.push(err_sq);
        total_error_sq += err_sq;
        sigma_h_energy_sq += h_energy_sq;
    }

    let energy_norm_sq = sigma_h_energy_sq + total_error_sq;
    if !total_error_sq.is_finite() || !energy_norm_sq.is_finite() {
        return Err(RecoveryError::NonFiniteResult);
    }

    let global_relative_error = if energy_norm_sq == 0.0 {
        0.0
    } else {
        (total_error_sq / energy_norm_sq).sqrt()
    };

    Ok(ZzErrorReport {
        element_error_sq,
        energy_norm_sq,
        global_relative_error,
    })
}

/// Computes per-element geometric quality metrics (`radius_ratio`, `edge_ratio`,
/// `min_dihedral_deg`, `max_dihedral_deg`) for every tetrahedron in `mesh`.
///
/// Validates `mesh` via [`TetMesh::validate`].
pub fn tet_quality(mesh: &TetMesh) -> Result<Vec<TetQuality>, RecoveryError> {
    mesh.validate()?;

    let mut out = Vec::with_capacity(mesh.tets.len());
    for &tet in &mesh.tets {
        let p0 = mesh.nodes[tet[0]];
        let p1 = mesh.nodes[tet[1]];
        let p2 = mesh.nodes[tet[2]];
        let p3 = mesh.nodes[tet[3]];

        let e01 = p1 - p0;
        let e02 = p2 - p0;
        let e03 = p3 - p0;
        let e12 = p2 - p1;
        let e13 = p3 - p1;
        let e23 = p3 - p2;

        let edge_lens = [
            e01.length(),
            e02.length(),
            e03.length(),
            e12.length(),
            e13.length(),
            e23.length(),
        ];
        let mut l_min = f64::INFINITY;
        let mut l_max = 0.0_f64;
        for &l in &edge_lens {
            if !l.is_finite() || l <= 0.0 {
                return Err(RecoveryError::NonFiniteResult);
            }
            l_min = l_min.min(l);
            l_max = l_max.max(l);
        }
        let edge_ratio = (l_max / l_min).max(1.0);

        // Rescale edge vectors by l_max for overflow/underflow-free volume, area, and circumradius.
        let inv_scale = 1.0 / l_max;
        let a = e01 * inv_scale;
        let b = e02 * inv_scale;
        let c = e03 * inv_scale;
        let ab = e12 * inv_scale;
        let ac = e13 * inv_scale;

        // Outward face area vectors (magnitude = 2 * rescaled face area) for a positively
        // oriented tet [p0, p1, p2, p3]:
        //   f0 opposite p0: (p2 - p1) x (p3 - p1)
        //   f1 opposite p1: (p3 - p0) x (p2 - p0)
        //   f2 opposite p2: (p1 - p0) x (p3 - p0)
        //   f3 opposite p3: (p2 - p0) x (p1 - p0)
        let f0 = ab.cross(ac);
        let f1 = c.cross(b);
        let f2 = a.cross(c);
        let f3 = b.cross(a);

        let f_vecs = [f0, f1, f2, f3];
        let mut f_lens = [0.0_f64; 4];
        let mut s2 = 0.0_f64;
        for k in 0..4 {
            let len = f_vecs[k].length();
            if !len.is_finite() || len <= 0.0 {
                return Err(RecoveryError::NonFiniteResult);
            }
            f_lens[k] = len;
            s2 += len;
        }

        // det6_hat = a . (b x c) > 0; r_in_hat = det6_hat / s2.
        // Circumcenter numerator w = a^2 (b x c) + b^2 (c x a) + c^2 (a x b)
        //                          = -(a^2 f1 + b^2 f2 + c^2 f3),
        // r_circ_hat = |w| / (2 * det6_hat), so 3 * r_in / r_circ = 6 * det6_hat^2 / (s2 * |w|).
        let det6_hat = a.dot(b.cross(c));
        let w = f1 * a.length_sq() + f2 * b.length_sq() + f3 * c.length_sq();
        let w_len = w.length();
        if !det6_hat.is_finite() || det6_hat <= 0.0 || !w_len.is_finite() || w_len <= 0.0 {
            return Err(RecoveryError::NonFiniteResult);
        }
        let radius_ratio = (6.0 * det6_hat * det6_hat / (s2 * w_len)).clamp(0.0, 1.0);

        let normals = [
            f0 / f_lens[0],
            f1 / f_lens[1],
            f2 / f_lens[2],
            f3 / f_lens[3],
        ];
        let mut min_dihedral_deg = f64::INFINITY;
        let mut max_dihedral_deg = 0.0_f64;
        for i in 0..4 {
            for j in (i + 1)..4 {
                let sin_a = normals[i].cross(normals[j]).length();
                let cos_a = -normals[i].dot(normals[j]);
                let angle_deg = sin_a.atan2(cos_a).to_degrees();
                min_dihedral_deg = min_dihedral_deg.min(angle_deg);
                max_dihedral_deg = max_dihedral_deg.max(angle_deg);
            }
        }

        if !radius_ratio.is_finite()
            || !edge_ratio.is_finite()
            || !min_dihedral_deg.is_finite()
            || !max_dihedral_deg.is_finite()
        {
            return Err(RecoveryError::NonFiniteResult);
        }

        out.push(TetQuality {
            radius_ratio,
            edge_ratio,
            min_dihedral_deg,
            max_dihedral_deg,
        });
    }

    Ok(out)
}

/// Computes aggregate quality statistics (min, max, mean) and a 10-bin `radius_ratio`
/// histogram over `[0.0, 1.0]` from per-element [`TetQuality`] values.
///
/// Returns [`RecoveryError::EmptyQualityInput`] if `qualities` is empty, or
/// [`RecoveryError::InvalidQualityMetric`] if any entry has non-finite or out-of-range
/// metrics.
pub fn quality_summary(qualities: &[TetQuality]) -> Result<MeshQualitySummary, RecoveryError> {
    if qualities.is_empty() {
        return Err(RecoveryError::EmptyQualityInput);
    }

    let mut min_radius_ratio = f64::INFINITY;
    let mut sum_radius_ratio = 0.0_f64;
    let mut max_edge_ratio = 0.0_f64;
    let mut sum_edge_ratio = 0.0_f64;
    let mut min_dihedral_deg = f64::INFINITY;
    let mut max_dihedral_deg = 0.0_f64;
    let mut radius_ratio_histogram = [0_usize; 10];

    for (element, q) in qualities.iter().enumerate() {
        if !q.radius_ratio.is_finite()
            || !(0.0..=1.0).contains(&q.radius_ratio)
            || !q.edge_ratio.is_finite()
            || q.edge_ratio < 1.0
            || !q.min_dihedral_deg.is_finite()
            || !(0.0..=180.0).contains(&q.min_dihedral_deg)
            || !q.max_dihedral_deg.is_finite()
            || !(0.0..=180.0).contains(&q.max_dihedral_deg)
            || q.min_dihedral_deg > q.max_dihedral_deg
        {
            return Err(RecoveryError::InvalidQualityMetric { element });
        }

        min_radius_ratio = min_radius_ratio.min(q.radius_ratio);
        sum_radius_ratio += q.radius_ratio;
        max_edge_ratio = max_edge_ratio.max(q.edge_ratio);
        sum_edge_ratio += q.edge_ratio;
        min_dihedral_deg = min_dihedral_deg.min(q.min_dihedral_deg);
        max_dihedral_deg = max_dihedral_deg.max(q.max_dihedral_deg);

        let bin = ((q.radius_ratio * 10.0).floor() as usize).min(9);
        radius_ratio_histogram[bin] += 1;
    }

    let count = qualities.len();
    let count_f = count as f64;
    let mean_radius_ratio = sum_radius_ratio / count_f;
    let mean_edge_ratio = sum_edge_ratio / count_f;
    if !mean_radius_ratio.is_finite() || !mean_edge_ratio.is_finite() {
        return Err(RecoveryError::NonFiniteResult);
    }

    Ok(MeshQualitySummary {
        count,
        min_radius_ratio,
        mean_radius_ratio,
        max_edge_ratio,
        mean_edge_ratio,
        min_dihedral_deg,
        max_dihedral_deg,
        radius_ratio_histogram,
    })
}

/// Selects elements for adaptive refinement via Dörfler (bulk) marking.
///
/// Sorts element indices by `element_error_sq` descending (breaking ties deterministically
/// by ascending element index) and returns the smallest prefix whose cumulative sum is at
/// least `theta * total`.
///
/// Edge cases:
/// - `theta` must be finite and in `(0.0, 1.0]`.
/// - All entries in `element_error_sq` must be finite and `>= 0.0`.
/// - An empty `element_error_sq` returns `Ok(Vec::new())`.
/// - `theta == 1.0` marks all elements (in sorted order) regardless of floating-point
///   rounding.
/// - When `total == 0.0` and `theta < 1.0`, returns `Ok(Vec::new())` (no element has
///   nonzero error).
/// - As `theta -> 0` when `total > 0.0`, marks the single argmax element (first index on
///   ties).
pub fn dorfler_mark(element_error_sq: &[f64], theta: f64) -> Result<Vec<usize>, RecoveryError> {
    if !theta.is_finite() || theta <= 0.0 || theta > 1.0 {
        return Err(RecoveryError::InvalidTheta { theta });
    }
    for (element, &value) in element_error_sq.iter().enumerate() {
        if !value.is_finite() || value < 0.0 {
            return Err(RecoveryError::InvalidElementError { element, value });
        }
    }
    if element_error_sq.is_empty() {
        return Ok(Vec::new());
    }

    let mut indices: Vec<usize> = (0..element_error_sq.len()).collect();
    indices.sort_by(|&a, &b| {
        element_error_sq[b]
            .total_cmp(&element_error_sq[a])
            .then_with(|| a.cmp(&b))
    });

    if theta == 1.0 {
        return Ok(indices);
    }

    let max_err = element_error_sq[indices[0]];
    if max_err == 0.0 {
        return Ok(Vec::new());
    }

    // Normalize by max_err so summation stays in [1, n] with zero risk of overflow/underflow.
    let total_norm: f64 = indices.iter().map(|&i| element_error_sq[i] / max_err).sum();
    let target = theta * total_norm;

    let mut marked = Vec::new();
    let mut cum = 0.0_f64;
    for idx in indices {
        marked.push(idx);
        cum += element_error_sq[idx] / max_err;
        if cum >= target {
            break;
        }
    }

    Ok(marked)
}

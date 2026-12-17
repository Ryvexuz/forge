//! Multi-profile engineering parts for the CAD -> FEM -> Game live link (Node 5.2).
//!
//! A [`PartProfile`] is a constant cross-section extruded along the canonical
//! rigid-body X axis (metres, Y-up, centred on the bounding box). `Box` is the
//! v1 rectangular solid: its mass properties and rigid body are identical to
//! the v1 `LiveDocument::publish_cad_part` path. `LBracket` and `HollowTube`
//! add open and closed thin-walled sections.
//!
//! The analysis is a clamped-root cantilever with a downward tip load, solved
//! with cubic Hermite Euler-Bernoulli beam finite elements. Static deflection
//! is exact at the nodes for this load case. The first bending frequency comes
//! from the consistent-mass generalised eigenproblem by inverse iteration.
//! Shear deformation, local buckling and torsion of the open L section are not
//! modelled; the result is an engineering preview, not a certified check.

use crate::{FemAnalysisPayload, LiveLinkError, MaterialSpec};

/// Beam elements used by [`cantilever_beam_fem`].
pub const PROFILE_FEM_ELEMENTS: usize = 16;
/// Tessellation used for the hollow tube's circular walls.
pub const TUBE_SEGMENTS: usize = 32;
/// Load case label recorded with every profile analysis.
pub const PROFILE_LOAD_CASE: &str = "cantilever_tip_load_neg_y";
/// Modal model label recorded with every profile analysis.
pub const PROFILE_MODAL_MODEL: &str = "euler_bernoulli_hermite16_consistent_mass";
/// Largest edge accepted for any profile dimension, in metres.
const MAX_EDGE_M: f64 = 1.0e3;
/// Largest accepted tip load in kN.
pub const MAX_PROFILE_LOAD_KN: f64 = 1.0e6;

fn invalid(msg: impl Into<String>) -> LiveLinkError {
    LiveLinkError::InvalidPhysics(msg.into())
}

/// Constant cross-section extruded along X. All dimensions are metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PartProfile {
    /// v1 rectangular solid. `dims_m` is `[length X, height Y, depth Z]`.
    Box { dims_m: [f64; 3] },
    /// Equal-thickness angle: a vertical web of `height_m` at the -Z edge and a
    /// horizontal flange of `depth_m` along the bottom (-Y) edge.
    LBracket {
        length_m: f64,
        height_m: f64,
        depth_m: f64,
        thickness_m: f64,
    },
    /// Circular hollow section on the X axis.
    HollowTube {
        length_m: f64,
        outer_diameter_m: f64,
        wall_m: f64,
    },
}

/// Cross-section properties about the section centroid, in the Y-Z plane.
#[derive(Debug, Clone, PartialEq)]
pub struct SectionProperties {
    pub area_m2: f64,
    /// Centroid in the centred bounding-box frame, `[y, z]`.
    pub centroid_m: [f64; 2],
    /// `∫ (y - yc)² dA`: resists bending under a vertical (Y) load.
    pub i_z_m4: f64,
    /// `∫ (z - zc)² dA`.
    pub i_y_m4: f64,
    /// `∫ (y - yc)(z - zc) dA`; zero for doubly symmetric sections.
    pub i_yz_m4: f64,
    /// Section outline points relative to the centroid, `[y, z]`, where the
    /// bending stress peaks.
    pub extreme_points_m: Vec<[f64; 2]>,
}

impl SectionProperties {
    /// Smallest principal second moment, which governs the first bending mode.
    pub fn i_min_m4(&self) -> f64 {
        let mean = 0.5 * (self.i_y_m4 + self.i_z_m4);
        let half = 0.5 * (self.i_z_m4 - self.i_y_m4);
        mean - half.hypot(self.i_yz_m4)
    }

    /// Effective vertical bending stiffness factor `(I_y I_z - I_yz²) / I_y`.
    /// For a vertical load on an unsymmetric section, the vertical deflection
    /// equals that of a symmetric beam with this second moment.
    pub fn i_vertical_m4(&self) -> f64 {
        (self.i_y_m4 * self.i_z_m4 - self.i_yz_m4 * self.i_yz_m4) / self.i_y_m4
    }

    /// Lateral (Z) deflection per unit vertical deflection, `I_yz / I_y`.
    pub fn lateral_ratio(&self) -> f64 {
        self.i_yz_m4 / self.i_y_m4
    }

    /// Largest bending stress magnitude for a moment `m_nm` about Z.
    pub fn max_bending_stress_pa(&self, m_nm: f64) -> f64 {
        let det = self.i_y_m4 * self.i_z_m4 - self.i_yz_m4 * self.i_yz_m4;
        self.extreme_points_m
            .iter()
            .map(|[y, z]| (m_nm * (self.i_y_m4 * y - self.i_yz_m4 * z) / det).abs())
            .fold(0.0, f64::max)
    }
}

/// Rigid-body properties of a profile part in the canonical centred frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProfileMassProperties {
    pub volume_m3: f64,
    pub mass_kg: f64,
    /// Centre of mass relative to the bounding-box centre.
    pub center_of_mass: [f64; 3],
    /// `[I_xx, I_yy, I_zz]` about the centre of mass.
    pub inertia_diag: [f64; 3],
    /// Inertia tensor off-diagonal entries `[I_xy, I_xz, I_yz]` (`-∫ab dm`).
    pub inertia_off_diag: [f64; 3],
}

// Axis-aligned rectangle in the section plane: (y0, y1, z0, z1).
type Rect = (f64, f64, f64, f64);

impl PartProfile {
    /// The v1 box in the canonical rigid-body frame.
    pub const fn from_box_dims(dims_m: [f64; 3]) -> Self {
        Self::Box { dims_m }
    }

    /// Stable identifier used in payloads and project files.
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Box { .. } => "box",
            Self::LBracket { .. } => "l_bracket",
            Self::HollowTube { .. } => "hollow_tube",
        }
    }

    pub const fn length_m(&self) -> f64 {
        match *self {
            Self::Box { dims_m } => dims_m[0],
            Self::LBracket { length_m, .. } | Self::HollowTube { length_m, .. } => length_m,
        }
    }

    /// Axis-aligned bounds `[X, Y, Z]` in metres.
    pub const fn bounds_m(&self) -> [f64; 3] {
        match *self {
            Self::Box { dims_m } => dims_m,
            Self::LBracket {
                length_m,
                height_m,
                depth_m,
                ..
            } => [length_m, height_m, depth_m],
            Self::HollowTube {
                length_m,
                outer_diameter_m,
                ..
            } => [length_m, outer_diameter_m, outer_diameter_m],
        }
    }

    /// Canonical dimension list, in the order written to payloads.
    pub fn parameters_m(&self) -> Vec<(&'static str, f64)> {
        match *self {
            Self::Box { dims_m: [x, y, z] } => vec![("length", x), ("height", y), ("depth", z)],
            Self::LBracket {
                length_m,
                height_m,
                depth_m,
                thickness_m,
            } => vec![
                ("length", length_m),
                ("height", height_m),
                ("depth", depth_m),
                ("thickness", thickness_m),
            ],
            Self::HollowTube {
                length_m,
                outer_diameter_m,
                wall_m,
            } => vec![
                ("length", length_m),
                ("outer_diameter", outer_diameter_m),
                ("wall", wall_m),
            ],
        }
    }

    pub fn validate(&self) -> Result<(), LiveLinkError> {
        if self
            .parameters_m()
            .iter()
            .any(|(_, v)| !v.is_finite() || *v <= 0.0 || *v > MAX_EDGE_M)
        {
            return Err(invalid(
                "profile dimensions must be finite, positive and at most 1 km",
            ));
        }
        match *self {
            Self::Box { .. } => {}
            Self::LBracket {
                height_m,
                depth_m,
                thickness_m,
                ..
            } => {
                if thickness_m >= height_m || thickness_m >= depth_m {
                    return Err(invalid(
                        "L bracket thickness must be below both leg lengths",
                    ));
                }
            }
            Self::HollowTube {
                outer_diameter_m,
                wall_m,
                ..
            } => {
                if 2.0 * wall_m >= outer_diameter_m {
                    return Err(invalid("tube wall must leave a bore"));
                }
            }
        }
        let s = self.section();
        if ![s.area_m2, s.i_y_m4, s.i_z_m4, s.i_min_m4()]
            .iter()
            .all(|v| v.is_finite() && *v > 0.0)
        {
            return Err(invalid("degenerate profile section"));
        }
        Ok(())
    }

    // Disjoint rectangles in the centred bounds frame (Y up, Z depth).
    fn rects(&self) -> Option<Vec<Rect>> {
        match *self {
            Self::Box { dims_m: [_, h, d] } => Some(vec![(-h / 2., h / 2., -d / 2., d / 2.)]),
            Self::LBracket {
                height_m: h,
                depth_m: d,
                thickness_m: t,
                ..
            } => {
                let (y0, z0) = (-h / 2., -d / 2.);
                Some(vec![
                    // Web, full height at the -Z edge.
                    (y0, y0 + h, z0, z0 + t),
                    // Flange, the rest of the bottom edge.
                    (y0, y0 + t, z0 + t, z0 + d),
                ])
            }
            Self::HollowTube { .. } => None,
        }
    }

    /// Section properties about the centroid.
    pub fn section(&self) -> SectionProperties {
        if let Self::HollowTube {
            outer_diameter_m,
            wall_m,
            ..
        } = *self
        {
            let ro = 0.5 * outer_diameter_m;
            let ri = ro - wall_m;
            let i = std::f64::consts::PI * (ro.powi(4) - ri.powi(4)) / 4.0;
            return SectionProperties {
                area_m2: std::f64::consts::PI * (ro * ro - ri * ri),
                centroid_m: [0.0, 0.0],
                i_z_m4: i,
                i_y_m4: i,
                i_yz_m4: 0.0,
                extreme_points_m: vec![[ro, 0.0], [-ro, 0.0], [0.0, ro], [0.0, -ro]],
            };
        }
        let rects = self.rects().expect("rectangular sections");
        let area: f64 = rects
            .iter()
            .map(|(y0, y1, z0, z1)| (y1 - y0) * (z1 - z0))
            .sum();
        let moment = |f: &dyn Fn(&Rect) -> f64| -> f64 {
            rects
                .iter()
                .map(|r| (r.1 - r.0) * (r.3 - r.2) * f(r))
                .sum::<f64>()
                / area
        };
        let yc = moment(&|r| 0.5 * (r.0 + r.1));
        let zc = moment(&|r| 0.5 * (r.2 + r.3));
        let (mut iz, mut iy, mut iyz) = (0.0, 0.0, 0.0);
        let mut points = Vec::new();
        for &(y0, y1, z0, z1) in &rects {
            let (b, h) = (z1 - z0, y1 - y0);
            let a = b * h;
            let (dy, dz) = (0.5 * (y0 + y1) - yc, 0.5 * (z0 + z1) - zc);
            iz += b * h.powi(3) / 12.0 + a * dy * dy;
            iy += h * b.powi(3) / 12.0 + a * dz * dz;
            iyz += a * dy * dz;
            for y in [y0, y1] {
                for z in [z0, z1] {
                    points.push([y - yc, z - zc]);
                }
            }
        }
        SectionProperties {
            area_m2: area,
            centroid_m: [yc, zc],
            i_z_m4: iz,
            i_y_m4: iy,
            i_yz_m4: iyz,
            extreme_points_m: points,
        }
    }

    /// Mass, centre of mass and inertia of the uniform-density extrusion.
    pub fn mass_properties(&self, material: &MaterialSpec) -> ProfileMassProperties {
        let rho = material.density_kg_m3;
        let len = self.length_m();
        if let Self::Box {
            dims_m: [lx, ly, lz],
        } = *self
        {
            // Same arithmetic as the v1 box path so the values are bit-identical.
            let volume_m3 = lx * ly * lz;
            let mass_kg = volume_m3 * rho;
            return ProfileMassProperties {
                volume_m3,
                mass_kg,
                center_of_mass: [0.0; 3],
                inertia_diag: [
                    (mass_kg / 12.0) * (ly * ly + lz * lz),
                    (mass_kg / 12.0) * (lx * lx + lz * lz),
                    (mass_kg / 12.0) * (lx * lx + ly * ly),
                ],
                inertia_off_diag: [0.0; 3],
            };
        }
        let s = self.section();
        let volume_m3 = s.area_m2 * len;
        let mass_kg = volume_m3 * rho;
        let axial = mass_kg * len * len / 12.0;
        ProfileMassProperties {
            volume_m3,
            mass_kg,
            center_of_mass: [0.0, s.centroid_m[0], s.centroid_m[1]],
            inertia_diag: [
                rho * len * (s.i_y_m4 + s.i_z_m4),
                axial + rho * len * s.i_y_m4,
                axial + rho * len * s.i_z_m4,
            ],
            inertia_off_diag: [0.0, 0.0, -rho * len * s.i_yz_m4],
        }
    }

    /// Vertex and triangle counts of the closed extrusion mesh.
    pub const fn mesh_counts(&self) -> (usize, usize) {
        match self {
            Self::Box { .. } => (8, 12),
            // Six outline corners: six side quads and two four-triangle caps.
            Self::LBracket { .. } => (12, 20),
            // Inner and outer rings at each end; wall quads and annular caps.
            Self::HollowTube { .. } => (4 * TUBE_SEGMENTS, 8 * TUBE_SEGMENTS),
        }
    }

    /// Canonical text written into the CAD asset payload.
    pub fn canonical_text(&self) -> String {
        let mut out = format!("profile={}", self.kind_name());
        for (name, value) in self.parameters_m() {
            out.push_str(&format!(";{name}_m={value:?}"));
        }
        out
    }
}

/// Static and modal cantilever result with the raw beam quantities.
#[derive(Debug, Clone, PartialEq)]
pub struct BeamStudy {
    pub payload: FemAnalysisPayload,
    /// Vertical tip deflection magnitude.
    pub tip_vertical_m: f64,
    /// Lateral tip deflection of unsymmetric sections.
    pub tip_lateral_m: f64,
    /// Root bending moment recovered from the reaction.
    pub root_moment_nm: f64,
    pub elements: usize,
}

// Hermite beam element stiffness and consistent mass for length `l`.
fn element(ei: f64, rho_a: f64, l: f64) -> ([[f64; 4]; 4], [[f64; 4]; 4]) {
    let k = ei / l.powi(3);
    let ke = [
        [12.0 * k, 6.0 * l * k, -12.0 * k, 6.0 * l * k],
        [6.0 * l * k, 4.0 * l * l * k, -6.0 * l * k, 2.0 * l * l * k],
        [-12.0 * k, -6.0 * l * k, 12.0 * k, -6.0 * l * k],
        [6.0 * l * k, 2.0 * l * l * k, -6.0 * l * k, 4.0 * l * l * k],
    ];
    let m = rho_a * l / 420.0;
    let me = [
        [156.0 * m, 22.0 * l * m, 54.0 * m, -13.0 * l * m],
        [
            22.0 * l * m,
            4.0 * l * l * m,
            13.0 * l * m,
            -3.0 * l * l * m,
        ],
        [54.0 * m, 13.0 * l * m, 156.0 * m, -22.0 * l * m],
        [
            -13.0 * l * m,
            -3.0 * l * l * m,
            -22.0 * l * m,
            4.0 * l * l * m,
        ],
    ];
    (ke, me)
}

// Assemble the clamped global matrices; DOFs are (w, θ) per free node.
fn assemble(ei: f64, rho_a: f64, len: f64, n: usize) -> (Vec<Vec<f64>>, Vec<Vec<f64>>) {
    let dofs = 2 * n;
    let mut k = vec![vec![0.0; dofs]; dofs];
    let mut m = vec![vec![0.0; dofs]; dofs];
    let (ke, me) = element(ei, rho_a, len / n as f64);
    for e in 0..n {
        // Element e couples node e and node e + 1; node 0 is clamped.
        let map = [2 * e, 2 * e + 1, 2 * e + 2, 2 * e + 3];
        for a in 0..4 {
            for b in 0..4 {
                if map[a] < 2 || map[b] < 2 {
                    continue;
                }
                k[map[a] - 2][map[b] - 2] += ke[a][b];
                m[map[a] - 2][map[b] - 2] += me[a][b];
            }
        }
    }
    (k, m)
}

// Cholesky factor of a symmetric positive definite matrix.
fn cholesky(a: &[Vec<f64>]) -> Result<Vec<Vec<f64>>, LiveLinkError> {
    let n = a.len();
    let mut l = vec![vec![0.0; n]; n];
    for i in 0..n {
        for j in 0..=i {
            let s: f64 = (0..j).map(|p| l[i][p] * l[j][p]).sum();
            if i == j {
                let d = a[i][i] - s;
                if !d.is_finite() || d <= 0.0 {
                    return Err(invalid("beam stiffness is not positive definite"));
                }
                l[i][i] = d.sqrt();
            } else {
                l[i][j] = (a[i][j] - s) / l[j][j];
            }
        }
    }
    Ok(l)
}

fn cholesky_solve(l: &[Vec<f64>], b: &[f64]) -> Vec<f64> {
    let n = l.len();
    let mut y = vec![0.0; n];
    for i in 0..n {
        y[i] = (b[i] - (0..i).map(|p| l[i][p] * y[p]).sum::<f64>()) / l[i][i];
    }
    let mut x = vec![0.0; n];
    for i in (0..n).rev() {
        x[i] = (y[i] - (i + 1..n).map(|p| l[p][i] * x[p]).sum::<f64>()) / l[i][i];
    }
    x
}

fn mat_vec(a: &[Vec<f64>], x: &[f64]) -> Vec<f64> {
    a.iter()
        .map(|row| row.iter().zip(x).map(|(p, q)| p * q).sum())
        .collect()
}

/// Lowest eigenvalue of `K φ = λ M φ` by inverse iteration with a Rayleigh quotient.
fn lowest_eigenvalue(k: &[Vec<f64>], m: &[Vec<f64>]) -> Result<f64, LiveLinkError> {
    let l = cholesky(k)?;
    // Start from the static deflection shape; it is close to the first mode.
    let mut x: Vec<f64> = (0..k.len())
        .map(|i| if i % 2 == 0 { 1.0 } else { 0.0 })
        .collect();
    let mut lambda = f64::NAN;
    for _ in 0..200 {
        let y = cholesky_solve(&l, &mat_vec(m, &x));
        let ky = mat_vec(k, &y);
        let my = mat_vec(m, &y);
        let num: f64 = y.iter().zip(&ky).map(|(a, b)| a * b).sum();
        let den: f64 = y.iter().zip(&my).map(|(a, b)| a * b).sum();
        let next = num / den;
        let scale = den.sqrt();
        x = y.iter().map(|v| v / scale).collect();
        if (next - lambda).abs() <= 1e-14 * next.abs() {
            return Ok(next);
        }
        lambda = next;
    }
    if lambda.is_finite() && lambda > 0.0 {
        Ok(lambda)
    } else {
        Err(invalid("modal iteration did not converge"))
    }
}

/// Clamped-root cantilever under a downward tip load of `load_kn`.
pub fn cantilever_beam_fem(
    profile: &PartProfile,
    material: &MaterialSpec,
    load_kn: f64,
) -> Result<BeamStudy, LiveLinkError> {
    profile.validate()?;
    material.validate()?;
    if !load_kn.is_finite() || load_kn <= 0.0 || load_kn > MAX_PROFILE_LOAD_KN {
        return Err(invalid("load_kn must be finite, positive and at most 1e6"));
    }
    let n = PROFILE_FEM_ELEMENTS;
    let s = profile.section();
    let len = profile.length_m();
    let e = material.youngs_modulus_pa;
    let force_n = load_kn * 1e3;
    let rho_a = material.density_kg_m3 * s.area_m2;

    let (k, _) = assemble(e * s.i_vertical_m4(), rho_a, len, n);
    let mut f = vec![0.0; 2 * n];
    f[2 * n - 2] = -force_n;
    let u = cholesky_solve(&cholesky(&k)?, &f);
    let tip_vertical_m = u[2 * n - 2].abs();
    let tip_lateral_m = tip_vertical_m * s.lateral_ratio().abs();

    // Root moment from the first element's internal forces (clamped node 0).
    let (ke, _) = element(e * s.i_vertical_m4(), rho_a, len / n as f64);
    let root_moment_nm = (ke[1][2] * u[0] + ke[1][3] * u[1]).abs();
    let max_von_mises_pa = s.max_bending_stress_pa(root_moment_nm);

    let (km, mm) = assemble(e * s.i_min_m4(), rho_a, len, n);
    let omega_sq = lowest_eigenvalue(&km, &mm)?;
    let natural_freq_hz = omega_sq.sqrt() / std::f64::consts::TAU;

    let payload = FemAnalysisPayload {
        max_von_mises_pa,
        safety_factor: Some(material.yield_strength_pa / max_von_mises_pa),
        max_displacement_m: tip_vertical_m.hypot(tip_lateral_m),
        natural_freq_hz: Some(natural_freq_hz),
    };
    payload.validate()?;
    Ok(BeamStudy {
        payload,
        tip_vertical_m,
        tip_lateral_m,
        root_moment_nm,
        elements: n,
    })
}

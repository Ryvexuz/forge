//! 3-way coupled electric-thermal-mechanical Joule heating solver on 3D linear
//! tetrahedral meshes (`Tet4`).
//!
//! Solves steady-state electric conduction
//!
//! ```text
//! -div(sigma(T) grad V) = 0   in Omega
//! ```
//!
//! with Dirichlet potential boundary conditions (`V = V_D`) and Neumann inward
//! current density boundary conditions (`-J . n_out = sigma grad V . n_out = j_in`),
//! computes per-element electric field `E = -grad V`, current density
//! `J = sigma * E`, and volumetric Joule heating `q = sigma * |E|^2`, and
//! couples into [`CoupledThermalProblem`] (1-way when `temp_coeff_per_k == 0`,
//! or damped 2-way Picard iteration when `sigma(T) = sigma_0 / (1 + alpha_R * (T - T_ref))`
//! varies with temperature) and [`CoupledThermoElasticProblem`] for 3-way
//! Electric -> Thermal -> Mechanical thermo-elastic analysis.
//!
//! All units are SI (m, V, A, S/m, W, K, Pa, N).
//!
//! # Sign conventions and discrete conservation
//!
//! - Every reported boundary current (`dirichlet_current_in_a` and
//!   `CurrentFluxFace::j_in_a_m2`) is positive **into** the solid domain.
//! - For linear `Tet4` Galerkin FEM, the discrete Kirchhoff current balance
//!   `sum(I_dirichlet_in) + sum(j_in * A_face)` and the discrete Poynting power
//!   balance `sum(I_dirichlet_in * V_dirichlet) + sum(j_in * A_face * V_face_mean)
//!   - sum(V_e * q_e)` both vanish to linear-solver machine precision.

use crate::{
    BoundaryFace, CoupledThermalProblem, CoupledThermoElasticProblem, MultiPhysicsConfig,
    MultiPhysicsError, NonlinearThermalOptions, ThermalGeometry, ThermalSolution,
    ThermoElasticSolution,
};
use fem::{CsrBuilder, FemConfig, SolverError, TetMesh, Vec3, tet_det6};
use std::collections::{BTreeMap, HashMap};

/// Temperature-dependent isotropic electrical conductor properties.
///
/// Electrical conductivity follows the linearized resistivity law
/// `sigma(T) = sigma_0 / (1 + alpha_R * (T - T_ref))`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ElectricalMaterial {
    /// Reference electrical conductivity `sigma_0` at `ref_temp_k`, S/m (`> 0`).
    pub conductivity_s_m: f64,
    /// Linear temperature coefficient of resistivity `alpha_R`, 1/K.
    /// Zero yields temperature-independent conductivity.
    pub temp_coeff_per_k: f64,
    /// Reference temperature `T_ref`, K.
    pub ref_temp_k: f64,
}

impl ElectricalMaterial {
    /// Temperature-independent electrical conductor with conductivity
    /// `conductivity_s_m` (S/m) and `ref_temp_k = 293.15` K.
    #[must_use]
    pub fn constant(conductivity_s_m: f64) -> Self {
        Self {
            conductivity_s_m,
            temp_coeff_per_k: 0.0,
            ref_temp_k: 293.15,
        }
    }

    /// Evaluates `sigma(T) = sigma_0 / (1 + alpha_R * (T - T_ref))` in S/m.
    ///
    /// Fails closed unless all parameters and `temp_k` are finite,
    /// `conductivity_s_m > 0`, and the resistivity denominator
    /// `1 + alpha_R * (temp_k - ref_temp_k) > 0`.
    pub fn conductivity_at(&self, temp_k: f64) -> Result<f64, SolverError> {
        self.validate_params()?;
        if !temp_k.is_finite() {
            return Err(SolverError::InvalidInput("temperature must be finite"));
        }
        let denom = 1.0 + self.temp_coeff_per_k * (temp_k - self.ref_temp_k);
        if !(denom.is_finite() && denom > 0.0) {
            return Err(SolverError::InvalidInput(
                "electrical resistivity denominator 1 + alpha_R * (T - T_ref) must be finite and positive",
            ));
        }
        let sigma = self.conductivity_s_m / denom;
        if !(sigma.is_finite() && sigma > 0.0) {
            return Err(SolverError::InvalidInput(
                "computed electrical conductivity must be finite and positive",
            ));
        }
        Ok(sigma)
    }

    fn validate_params(&self) -> Result<(), SolverError> {
        if !(self.conductivity_s_m.is_finite() && self.conductivity_s_m > 0.0) {
            return Err(SolverError::InvalidInput(
                "electrical conductivity must be finite and positive",
            ));
        }
        if !self.temp_coeff_per_k.is_finite() {
            return Err(SolverError::InvalidInput(
                "electrical temperature coefficient must be finite",
            ));
        }
        if !self.ref_temp_k.is_finite() {
            return Err(SolverError::InvalidInput(
                "electrical reference temperature must be finite",
            ));
        }
        Ok(())
    }
}

/// Prescribed inward current density on a boundary triangle face, A/m^2.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurrentFluxFace {
    pub face: BoundaryFace,
    /// Prescribed current density positive **into** the domain, A/m^2.
    pub j_in_a_m2: f64,
}

/// Picard fixed-point iteration controls for two-way Joule-thermal coupling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JouleCouplingOptions {
    /// Maximum Picard iterations (`>= 1`).
    pub max_picard_iters: usize,
    /// Convergence tolerance on maximum element-average temperature change, K (`> 0`).
    pub temp_tol_k: f64,
    /// Under-relaxation factor `omega` in `(0, 1]`. `1.0` uses undamped updates.
    pub relaxation: f64,
}

impl Default for JouleCouplingOptions {
    fn default() -> Self {
        Self {
            max_picard_iters: 50,
            temp_tol_k: 1e-9,
            relaxation: 1.0,
        }
    }
}

impl JouleCouplingOptions {
    fn validate(&self) -> Result<(), SolverError> {
        if self.max_picard_iters == 0 {
            return Err(SolverError::InvalidInput(
                "max_picard_iters must be at least 1",
            ));
        }
        if !(self.temp_tol_k.is_finite() && self.temp_tol_k > 0.0) {
            return Err(SolverError::InvalidInput(
                "temp_tol_k must be finite and positive",
            ));
        }
        if !(self.relaxation.is_finite() && self.relaxation > 0.0 && self.relaxation <= 1.0) {
            return Err(SolverError::InvalidInput(
                "relaxation must be finite and in (0, 1]",
            ));
        }
        Ok(())
    }
}

/// Steady-state electric conduction solution and discrete conservation diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct ElectricalSolution {
    /// Nodal electric potential `V`, V.
    pub potentials_v: Vec<f64>,
    /// Net current **into** the domain at each fixed-voltage node `(node, I_in_a)`,
    /// in the order of [`JouleHeatingProblem::fix_voltage`] calls.
    pub dirichlet_current_in_a: Vec<(usize, f64)>,
    /// Constant electric field `E = -grad V` in each tetrahedron, V/m.
    pub element_e_field_v_m: Vec<[f64; 3]>,
    /// Constant current density `J = sigma * E` in each tetrahedron, A/m^2.
    pub element_current_density_a_m2: Vec<[f64; 3]>,
    /// Constant volumetric Joule heat generation `q = sigma * |E|^2` in each
    /// tetrahedron, W/m^3.
    pub element_joule_heat_w_m3: Vec<f64>,
    /// Total Joule heating power `sum(V_e * q_e)`, W.
    pub total_joule_power_w: f64,
    /// Discrete Kirchhoff current balance residual:
    /// `sum(I_dirichlet_in) + sum(j_in * area)`, A.
    pub current_balance_residual_a: f64,
    /// Discrete Poynting power balance residual:
    /// `sum(I_dirichlet_in * V_dirichlet) + sum(integral_face j_in * V dA) - total_joule_power_w`, W.
    pub power_balance_residual_w: f64,
}

/// Coupled electric-thermal solution (1-way or converged 2-way Picard).
#[derive(Debug, Clone, PartialEq)]
pub struct JouleThermalSolution {
    pub electrical: ElectricalSolution,
    pub thermal: ThermalSolution,
    /// Number of coupled iterations performed (`1` for temperature-independent
    /// conductivity).
    pub picard_iterations: usize,
    /// Maximum element-average temperature difference `max |T_new - T_prev|` on
    /// the final iteration (`0.0` for 1-way solves), K.
    pub max_temp_delta_k: f64,
}

/// 3-way coupled electric-thermal-mechanical solution.
#[derive(Debug, Clone, PartialEq)]
pub struct JouleThermoElasticSolution {
    pub joule_thermal: JouleThermalSolution,
    pub elastic: ThermoElasticSolution,
}

/// 3D `Tet4` steady-state electric conduction and Joule heating problem.
///
/// Mirrors [`CoupledThermalProblem`]: construct with a [`TetMesh`] and material
/// assignment, prescribe voltage (`fix_voltage`) and/or inward current density
/// (`add_current_flux`) boundary conditions, then solve standalone electrical,
/// 2-way electric-thermal, or 3-way electric-thermal-mechanical problems.
/// Unspecified boundary faces are electrically insulated (`j_in = 0`).
#[derive(Debug, Clone, PartialEq)]
pub struct JouleHeatingProblem {
    mesh: TetMesh,
    materials: Vec<ElectricalMaterial>,
    element_material: Vec<usize>,
    fixed_voltages: Vec<(usize, f64)>,
    current_fluxes: Vec<CurrentFluxFace>,
}

struct TetGeometry {
    nodes: [usize; 4],
    volume: f64,
    grads: [Vec3; 4],
}

fn sorted_tri(mut face: [usize; 3]) -> [usize; 3] {
    face.sort_unstable();
    face
}

fn map_mp_err(err: MultiPhysicsError) -> SolverError {
    match err {
        MultiPhysicsError::InvalidParams(msg) => SolverError::InvalidInput(msg),
        MultiPhysicsError::ElementLimitExceeded => SolverError::DofLimitExceeded,
        MultiPhysicsError::SingularSystem => SolverError::SingularSystem,
    }
}

fn dsu_root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

impl JouleHeatingProblem {
    /// Creates a multi-material Joule heating problem where
    /// `element_material[e]` indexes `materials` for tetrahedron `e`.
    #[must_use]
    pub fn new(
        mesh: TetMesh,
        materials: Vec<ElectricalMaterial>,
        element_material: Vec<usize>,
    ) -> Self {
        Self {
            mesh,
            materials,
            element_material,
            fixed_voltages: Vec::new(),
            current_fluxes: Vec::new(),
        }
    }

    /// Creates a homogeneous Joule heating problem assigning `material` to
    /// every tetrahedron in `mesh`.
    #[must_use]
    pub fn uniform(mesh: TetMesh, material: ElectricalMaterial) -> Self {
        let elem_count = mesh.tets.len();
        Self::new(mesh, vec![material], vec![0; elem_count])
    }

    #[must_use]
    pub fn mesh(&self) -> &TetMesh {
        &self.mesh
    }

    /// Materials indexed by [`Self::element_material`].
    #[must_use]
    pub fn materials(&self) -> &[ElectricalMaterial] {
        &self.materials
    }

    /// Material index of each tetrahedron.
    #[must_use]
    pub fn element_material(&self) -> &[usize] {
        &self.element_material
    }

    /// Prescribed nodal voltages `(node, voltage_v)` in call order.
    #[must_use]
    pub fn fixed_voltages(&self) -> &[(usize, f64)] {
        &self.fixed_voltages
    }

    /// Prescribed inward current flux faces in call order.
    #[must_use]
    pub fn current_fluxes(&self) -> &[CurrentFluxFace] {
        &self.current_fluxes
    }

    #[must_use]
    pub fn node_count(&self) -> usize {
        self.mesh.nodes.len()
    }

    #[must_use]
    pub fn element_count(&self) -> usize {
        self.mesh.tets.len()
    }

    /// Prescribes electric potential `voltage_v` (V) at `node`.
    pub fn fix_voltage(&mut self, node: usize, voltage_v: f64) -> &mut Self {
        self.fixed_voltages.push((node, voltage_v));
        self
    }

    /// Prescribes uniform inward current density `j_in_a_m2` (A/m^2, positive
    /// into the domain) on exterior boundary triangle `face`.
    pub fn add_current_flux(&mut self, face: BoundaryFace, j_in_a_m2: f64) -> &mut Self {
        self.current_fluxes.push(CurrentFluxFace { face, j_in_a_m2 });
        self
    }

    /// All exterior boundary triangle faces, sorted by node index.
    #[must_use]
    pub fn boundary_faces(&self) -> Vec<BoundaryFace> {
        let mut count = BTreeMap::<[usize; 3], usize>::new();
        for t in &self.mesh.tets {
            for skip in 0..4 {
                let mut face = [0; 3];
                let mut k = 0;
                for (i, &n) in t.iter().enumerate() {
                    if i != skip {
                        face[k] = n;
                        k += 1;
                    }
                }
                *count.entry(sorted_tri(face)).or_insert(0) += 1;
            }
        }
        count
            .into_iter()
            .filter(|&(_, c)| c == 1)
            .map(|(f, _)| BoundaryFace::Triangle(f))
            .collect()
    }

    /// Exterior boundary faces whose triangle centroid satisfies `keep`.
    #[must_use]
    pub fn boundary_faces_where(&self, keep: impl Fn(Vec3) -> bool) -> Vec<BoundaryFace> {
        self.boundary_faces()
            .into_iter()
            .filter(|&face| match face {
                BoundaryFace::Triangle(tri) => {
                    if tri.iter().any(|&n| n >= self.mesh.nodes.len()) {
                        return false;
                    }
                    let c = (self.mesh.nodes[tri[0]]
                        + self.mesh.nodes[tri[1]]
                        + self.mesh.nodes[tri[2]])
                        * (1.0 / 3.0);
                    keep(c)
                }
                BoundaryFace::BarEnd(_) => false,
            })
            .collect()
    }

    /// Validates mesh geometry and computes per-tet volumes and shape-function gradients.
    fn prepare_geometry(&self, limits: &MultiPhysicsConfig) -> Result<Vec<TetGeometry>, SolverError> {
        let n_nodes = self.mesh.nodes.len();
        let n_tets = self.mesh.tets.len();
        if n_nodes == 0 || n_tets == 0 {
            return Err(SolverError::InvalidInput("mesh has no nodes or elements"));
        }
        if n_tets > limits.max_elems {
            return Err(SolverError::DofLimitExceeded);
        }
        if self.mesh.nodes.iter().any(|p| !p.is_finite()) {
            return Err(SolverError::InvalidInput(
                "mesh contains non-finite node coordinates",
            ));
        }

        let mut used = vec![false; n_nodes];
        let mut geom = Vec::with_capacity(n_tets);
        for &tet in &self.mesh.tets {
            if tet.iter().any(|&node| node >= n_nodes) {
                return Err(SolverError::InvalidInput("tet node index out of range"));
            }
            let det6 = tet_det6(&self.mesh.nodes, tet);
            if !(det6.is_finite() && det6 > 0.0) {
                return Err(SolverError::InvalidInput("tet is inverted or degenerate"));
            }
            let vol = det6 / 6.0;
            if !(vol.is_finite() && vol > 0.0) {
                return Err(SolverError::InvalidInput("tet has non-positive volume"));
            }
            let p0 = self.mesh.nodes[tet[0]];
            let e1 = self.mesh.nodes[tet[1]] - p0;
            let e2 = self.mesh.nodes[tet[2]] - p0;
            let e3 = self.mesh.nodes[tet[3]] - p0;
            let inv = 1.0 / det6;
            let g1 = e2.cross(e3) * inv;
            let g2 = e3.cross(e1) * inv;
            let g3 = e1.cross(e2) * inv;
            let g0 = (g1 + g2 + g3) * -1.0;
            if ![g0, g1, g2, g3].iter().all(|g| g.is_finite()) {
                return Err(SolverError::InvalidInput("non-finite tet shape gradient"));
            }
            for &node in &tet {
                used[node] = true;
            }
            geom.push(TetGeometry {
                nodes: tet,
                volume: vol,
                grads: [g0, g1, g2, g3],
            });
        }
        if used.iter().any(|&u| !u) {
            return Err(SolverError::InvalidInput(
                "every node must belong to an element",
            ));
        }
        Ok(geom)
    }

    fn validate_materials(&self) -> Result<(), SolverError> {
        if self.materials.is_empty() {
            return Err(SolverError::InvalidInput("no electrical materials provided"));
        }
        for mat in &self.materials {
            mat.validate_params()?;
        }
        if self.element_material.len() != self.mesh.tets.len() {
            return Err(SolverError::DimensionMismatch);
        }
        if self
            .element_material
            .iter()
            .any(|&m| m >= self.materials.len())
        {
            return Err(SolverError::InvalidInput(
                "element material index out of range",
            ));
        }
        Ok(())
    }

    /// Validates Dirichlet and Neumann BCs, returns resolved `(nodes, area, j_in)`
    /// for every current-flux face, and verifies every connected component is grounded.
    fn prepare_bcs(&self) -> Result<Vec<([usize; 3], f64, f64)>, SolverError> {
        let n_nodes = self.mesh.nodes.len();
        let mut seen_fixed = vec![false; n_nodes];
        for &(node, v) in &self.fixed_voltages {
            if node >= n_nodes {
                return Err(SolverError::InvalidInput(
                    "fixed voltage node index out of range",
                ));
            }
            if !v.is_finite() {
                return Err(SolverError::InvalidInput("fixed voltage must be finite"));
            }
            if seen_fixed[node] {
                return Err(SolverError::InvalidInput(
                    "duplicate fixed voltage on same node",
                ));
            }
            seen_fixed[node] = true;
        }

        // Validate Neumann current-flux faces against exterior boundary ownership.
        let mut resolved_fluxes = Vec::with_capacity(self.current_fluxes.len());
        if !self.current_fluxes.is_empty() {
            let mut face_owners: HashMap<[usize; 3], usize> =
                HashMap::with_capacity(2 * self.mesh.tets.len());
            for &[a, b, c, d] in &self.mesh.tets {
                for tri in [[a, b, c], [a, b, d], [a, c, d], [b, c, d]] {
                    *face_owners.entry(sorted_tri(tri)).or_insert(0) += 1;
                }
            }
            for cf in &self.current_fluxes {
                if !cf.j_in_a_m2.is_finite() {
                    return Err(SolverError::InvalidInput(
                        "prescribed current flux must be finite",
                    ));
                }
                let BoundaryFace::Triangle(tri) = cf.face else {
                    return Err(SolverError::InvalidInput(
                        "current flux face must be a boundary triangle",
                    ));
                };
                if tri.iter().any(|&n| n >= n_nodes) {
                    return Err(SolverError::InvalidInput(
                        "current flux face node out of range",
                    ));
                }
                let key = sorted_tri(tri);
                if key[0] == key[1] || key[1] == key[2] {
                    return Err(SolverError::InvalidInput(
                        "current flux face has repeated nodes",
                    ));
                }
                if face_owners.get(&key) != Some(&1) {
                    return Err(SolverError::InvalidInput(
                        "current flux face is not an exterior boundary face",
                    ));
                }
                let [p0, p1, p2] = tri.map(|n| self.mesh.nodes[n]);
                let area = 0.5 * (p1 - p0).cross(p2 - p0).length();
                if !(area.is_finite() && area > 0.0) {
                    return Err(SolverError::InvalidInput(
                        "current flux face has non-positive area",
                    ));
                }
                resolved_fluxes.push((tri, area, cf.j_in_a_m2));
            }
        }

        // Check that every connected component has at least one fixed-voltage node.
        if self.fixed_voltages.is_empty() {
            return Err(SolverError::SingularSystem);
        }
        let mut parent: Vec<usize> = (0..n_nodes).collect();
        for tet in &self.mesh.tets {
            for &node in &tet[1..] {
                let a = dsu_root(&mut parent, tet[0]);
                let b = dsu_root(&mut parent, node);
                parent[a] = b;
            }
        }
        let mut grounded = vec![false; n_nodes];
        for &(node, _) in &self.fixed_voltages {
            let r = dsu_root(&mut parent, node);
            grounded[r] = true;
        }
        for i in 0..n_nodes {
            if !grounded[dsu_root(&mut parent, i)] {
                return Err(SolverError::SingularSystem);
            }
        }

        Ok(resolved_fluxes)
    }

    /// Evaluates per-element conductivities for optional element temperatures.
    fn element_conductivities(
        &self,
        element_temps_k: Option<&[f64]>,
    ) -> Result<Vec<f64>, SolverError> {
        let n_tets = self.mesh.tets.len();
        if let Some(temps) = element_temps_k
            && temps.len() != n_tets
        {
            return Err(SolverError::DimensionMismatch);
        }
        let mut sigmas = Vec::with_capacity(n_tets);
        for (e, &mat_idx) in self.element_material.iter().enumerate() {
            let mat = self.materials[mat_idx];
            let t_k = match element_temps_k {
                Some(temps) => temps[e],
                None => mat.ref_temp_k,
            };
            sigmas.push(mat.conductivity_at(t_k)?);
        }
        Ok(sigmas)
    }

    /// Internal solve given pre-validated geometry, BCs, and conductivities.
    fn solve_electrical_prepared(
        &self,
        geom: &[TetGeometry],
        fluxes: &[([usize; 3], f64, f64)],
        sigmas: &[f64],
    ) -> Result<ElectricalSolution, SolverError> {
        let n_nodes = self.mesh.nodes.len();
        let mut builder = CsrBuilder::new(n_nodes, n_nodes)?;
        for (el, &sigma) in geom.iter().zip(sigmas) {
            let scale = sigma * el.volume;
            let mut ke = [0.0_f64; 16];
            for i in 0..4 {
                for j in 0..4 {
                    ke[i * 4 + j] = scale * el.grads[i].dot(el.grads[j]);
                }
            }
            builder.add_local_matrix(&el.nodes, &ke);
        }

        let mut rhs = vec![0.0_f64; n_nodes];
        for &(tri, area, j_in) in fluxes {
            let nodal_i = j_in * area / 3.0;
            for node in tri {
                rhs[node] += nodal_i;
            }
        }

        // CsrBuilder::solve_with_reactions returns reactions = (K V - f) at
        // each Dirichlet node, which is the net current INTO the domain.
        let (potentials_v, reactions) = builder.solve_with_reactions(rhs, &self.fixed_voltages)?;
        if potentials_v.iter().any(|v| !v.is_finite()) {
            return Err(SolverError::InvalidInput("non-finite electric potential"));
        }

        let dirichlet_current_in_a: Vec<(usize, f64)> = self
            .fixed_voltages
            .iter()
            .zip(reactions)
            .map(|(&(node, _), i_in)| (node, i_in))
            .collect();

        let n_tets = geom.len();
        let mut element_e_field_v_m = Vec::with_capacity(n_tets);
        let mut element_current_density_a_m2 = Vec::with_capacity(n_tets);
        let mut element_joule_heat_w_m3 = Vec::with_capacity(n_tets);
        let mut total_joule_power_w = 0.0_f64;

        for (el, &sigma) in geom.iter().zip(sigmas) {
            let mut grad_v = Vec3::new(0.0, 0.0, 0.0);
            for (&node, &g) in el.nodes.iter().zip(&el.grads) {
                grad_v += g * potentials_v[node];
            }
            let e_vec = grad_v * -1.0;
            let j_vec = e_vec * sigma;
            let q = sigma * e_vec.length_sq();
            element_e_field_v_m.push([e_vec.x, e_vec.y, e_vec.z]);
            element_current_density_a_m2.push([j_vec.x, j_vec.y, j_vec.z]);
            element_joule_heat_w_m3.push(q);
            total_joule_power_w += el.volume * q;
        }

        let dirichlet_current_sum: f64 = dirichlet_current_in_a.iter().map(|&(_, i)| i).sum();
        let neumann_current_sum: f64 = fluxes.iter().map(|&(_, area, j_in)| j_in * area).sum();
        let current_balance_residual_a = dirichlet_current_sum + neumann_current_sum;

        let dirichlet_power_in_w: f64 = dirichlet_current_in_a
            .iter()
            .map(|&(node, i_in)| i_in * potentials_v[node])
            .sum();
        let neumann_power_in_w: f64 = fluxes
            .iter()
            .map(|&(tri, area, j_in)| {
                let v_mean =
                    (potentials_v[tri[0]] + potentials_v[tri[1]] + potentials_v[tri[2]]) / 3.0;
                j_in * area * v_mean
            })
            .sum();
        let power_balance_residual_w =
            dirichlet_power_in_w + neumann_power_in_w - total_joule_power_w;

        if !total_joule_power_w.is_finite()
            || !current_balance_residual_a.is_finite()
            || !power_balance_residual_w.is_finite()
        {
            return Err(SolverError::InvalidInput(
                "non-finite electrical power or conservation residual",
            ));
        }

        Ok(ElectricalSolution {
            potentials_v,
            dirichlet_current_in_a,
            element_e_field_v_m,
            element_current_density_a_m2,
            element_joule_heat_w_m3,
            total_joule_power_w,
            current_balance_residual_a,
            power_balance_residual_w,
        })
    }

    /// Solves the steady-state electric conduction problem on the tetrahedral mesh.
    ///
    /// When `element_temps_k` is `Some(temps)`, each element's conductivity is
    /// evaluated at `temps[e]` via [`ElectricalMaterial::conductivity_at`].
    /// When `None`, each element is evaluated at its material's `ref_temp_k`.
    pub fn solve_electrical(
        &self,
        element_temps_k: Option<&[f64]>,
        limits: &MultiPhysicsConfig,
    ) -> Result<ElectricalSolution, SolverError> {
        let geom = self.prepare_geometry(limits)?;
        self.validate_materials()?;
        let sigmas = self.element_conductivities(element_temps_k)?;
        let fluxes = self.prepare_bcs()?;
        self.solve_electrical_prepared(&geom, &fluxes, &sigmas)
    }

    /// Solves the coupled electric-thermal steady-state problem.
    ///
    /// Clones `thermal_base`, injects the per-element volumetric Joule heat
    /// `element_joule_heat_w_m3` via [`CoupledThermalProblem::add_volumetric_source`],
    /// and solves via [`CoupledThermalProblem::solve_steady`] (or
    /// [`CoupledThermalProblem::solve_steady_nonlinear_with`] when radiative
    /// faces are present on `thermal_base`).
    ///
    /// - When every element has `temp_coeff_per_k == 0.0`, performs a single
    ///   1-way solve (`picard_iterations = 1`, `max_temp_delta_k = 0.0`).
    /// - When any element has `temp_coeff_per_k != 0.0`, performs damped 2-way
    ///   Picard fixed-point iteration until the maximum element-average
    ///   temperature residual `max_e |T_new[e] - T_prev[e]| <= opts.temp_tol_k`,
    ///   failing closed with [`SolverError::DidNotConverge`] if
    ///   `opts.max_picard_iters` is exceeded.
    pub fn solve_coupled_thermal(
        &self,
        thermal_base: &CoupledThermalProblem,
        limits: &MultiPhysicsConfig,
        opts: &JouleCouplingOptions,
    ) -> Result<JouleThermalSolution, SolverError> {
        opts.validate()?;
        match thermal_base.geometry() {
            ThermalGeometry::Tet(thermal_mesh) if *thermal_mesh == self.mesh => {}
            ThermalGeometry::Tet(_) => {
                return Err(SolverError::InvalidInput(
                    "electrical mesh does not match thermal_base mesh",
                ));
            }
            ThermalGeometry::Bar { .. } => {
                return Err(SolverError::InvalidInput(
                    "Joule-thermal coupling requires a 3D TetMesh thermal_base",
                ));
            }
        }

        let geom = self.prepare_geometry(limits)?;
        self.validate_materials()?;
        let fluxes = self.prepare_bcs()?;

        let two_way = self
            .element_material
            .iter()
            .any(|&m| self.materials[m].temp_coeff_per_k != 0.0);

        let solve_thermal_step =
            |joule_heat: &[f64], warm_start: Option<&[f64]>| -> Result<ThermalSolution, SolverError> {
                let mut thermal = thermal_base.clone();
                for (e, &q_e) in joule_heat.iter().enumerate() {
                    thermal.add_volumetric_source(e, q_e);
                }
                if thermal.radiative_faces().is_empty() {
                    thermal.solve_steady(limits).map_err(map_mp_err)
                } else if let Some(prev) = warm_start
                    && prev.iter().all(|t| t.is_finite() && *t > 0.0)
                {
                    let nl_opts = NonlinearThermalOptions {
                        initial_k: Some(prev.to_vec()),
                        ..NonlinearThermalOptions::default()
                    };
                    thermal
                        .solve_steady_nonlinear_with(limits, &nl_opts)
                        .map(|s| s.thermal)
                        .map_err(map_mp_err)
                } else {
                    thermal
                        .solve_steady_nonlinear(limits)
                        .map(|s| s.thermal)
                        .map_err(map_mp_err)
                }
            };

        if !two_way {
            let sigmas = self.element_conductivities(None)?;
            let electrical = self.solve_electrical_prepared(&geom, &fluxes, &sigmas)?;
            let thermal = solve_thermal_step(&electrical.element_joule_heat_w_m3, None)?;
            return Ok(JouleThermalSolution {
                electrical,
                thermal,
                picard_iterations: 1,
                max_temp_delta_k: 0.0,
            });
        }

        let mut elem_temps: Vec<f64> = self
            .element_material
            .iter()
            .map(|&m| self.materials[m].ref_temp_k)
            .collect();
        let mut prev_nodal_temps: Option<Vec<f64>> = None;

        for iter in 1..=opts.max_picard_iters {
            let sigmas = self.element_conductivities(Some(&elem_temps))?;
            let electrical = self.solve_electrical_prepared(&geom, &fluxes, &sigmas)?;
            let thermal = solve_thermal_step(
                &electrical.element_joule_heat_w_m3,
                prev_nodal_temps.as_deref(),
            )?;

            let mut max_delta = 0.0_f64;
            let mut next_elem_temps = Vec::with_capacity(geom.len());
            for (el, &t_old) in geom.iter().zip(&elem_temps) {
                let t_new = 0.25
                    * (thermal.temperatures_k[el.nodes[0]]
                        + thermal.temperatures_k[el.nodes[1]]
                        + thermal.temperatures_k[el.nodes[2]]
                        + thermal.temperatures_k[el.nodes[3]]);
                let delta = (t_new - t_old).abs();
                if !delta.is_finite() {
                    return Err(SolverError::InvalidInput(
                        "non-finite temperature change during Picard iteration",
                    ));
                }
                if delta > max_delta {
                    max_delta = delta;
                }
                next_elem_temps.push(t_old + opts.relaxation * (t_new - t_old));
            }

            if max_delta <= opts.temp_tol_k {
                return Ok(JouleThermalSolution {
                    electrical,
                    thermal,
                    picard_iterations: iter,
                    max_temp_delta_k: max_delta,
                });
            }

            elem_temps = next_elem_temps;
            prev_nodal_temps = Some(thermal.temperatures_k);
        }

        Err(SolverError::DidNotConverge)
    }

    /// Solves the 3-way coupled electric-thermal-mechanical problem.
    ///
    /// Runs [`Self::solve_coupled_thermal`] and feeds the converged thermal
    /// solution into [`CoupledThermoElasticProblem::solve`].
    pub fn solve_coupled_thermo_elastic(
        &self,
        thermal_base: &CoupledThermalProblem,
        elastic_problem: &CoupledThermoElasticProblem,
        mp_cfg: &MultiPhysicsConfig,
        fem_cfg: &FemConfig,
        opts: &JouleCouplingOptions,
    ) -> Result<JouleThermoElasticSolution, SolverError> {
        if *elastic_problem.mesh() != self.mesh {
            return Err(SolverError::InvalidInput(
                "electrical mesh does not match elastic_problem mesh",
            ));
        }
        let joule_thermal = self.solve_coupled_thermal(thermal_base, mp_cfg, opts)?;
        let elastic = elastic_problem
            .solve(&joule_thermal.thermal, fem_cfg)
            .map_err(map_mp_err)?;
        Ok(JouleThermoElasticSolution {
            joule_thermal,
            elastic,
        })
    }
}

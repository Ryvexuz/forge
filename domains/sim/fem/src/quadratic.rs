//! Straight-sided, ten-node tetrahedra for small-strain isotropic elasticity.

use crate::{CsrBuilder, FemConfig, SolverError, TetMesh, Vec3, tet_det6};
use std::collections::{BTreeMap, BTreeSet};

const EDGES: [(usize, usize); 6] = [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)];

/// The original vertices keep their indices. Adjacent elements share one
/// displacement node on each edge, including diagonals on boundary faces.
pub struct Tet10Mesh {
    nodes: Vec<Vec3>,
    elements: Vec<[usize; 10]>,
    midpoints: BTreeMap<(usize, usize), usize>,
}

pub struct Tet10Solution {
    /// Interleaved x, y, z translations, in mesh node order.
    pub displacements: Vec<f64>,
    /// Largest element-side stress, without nodal averaging.
    pub max_von_mises_pa: f64,
    /// Volume root mean square of the element stress field.
    pub rms_von_mises_pa: f64,
    /// Maximum incident element stress at each original mesh vertex.
    pub vertex_peaks_pa: Vec<f64>,
    /// Restrained forces in the same order as the prescribed DOFs.
    pub reactions_n: Vec<f64>,
}

impl Tet10Mesh {
    pub fn from_linear(mesh: &TetMesh, cfg: &FemConfig) -> Result<Self, SolverError> {
        if mesh.nodes.len() > cfg.max_dofs / 3 {
            return Err(SolverError::DofLimitExceeded);
        }
        if mesh.tets.is_empty() || mesh.nodes.iter().any(|p| !p.is_finite()) {
            return Err(SolverError::InvalidInput("empty or non-finite tet mesh"));
        }
        let mut nodes = mesh.nodes.clone();
        let mut elements = Vec::with_capacity(mesh.tets.len());
        let mut midpoints = BTreeMap::new();
        for &tet in &mesh.tets {
            if tet.iter().any(|&i| i >= mesh.nodes.len()) {
                return Err(SolverError::InvalidInput("tet node index out of range"));
            }
            let det = tet_det6(&mesh.nodes, tet);
            if !det.is_finite() || det <= 1e-18 {
                return Err(SolverError::InvalidInput(
                    "degenerate or inverted tetrahedron",
                ));
            }
            let mut ids = [0; 10];
            ids[..4].copy_from_slice(&tet);
            for (k, (i, j)) in EDGES.iter().copied().enumerate() {
                let (a, b) = (tet[i], tet[j]);
                let entry = midpoints.entry((a.min(b), a.max(b)));
                ids[k + 4] = match entry {
                    std::collections::btree_map::Entry::Occupied(e) => *e.get(),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        if nodes.len() >= cfg.max_dofs / 3 {
                            return Err(SolverError::DofLimitExceeded);
                        }
                        nodes.push(nodes[a] * 0.5 + nodes[b] * 0.5);
                        *e.insert(nodes.len() - 1)
                    }
                };
            }
            elements.push(ids);
        }
        Ok(Self {
            nodes,
            elements,
            midpoints,
        })
    }

    pub fn nodes(&self) -> &[Vec3] {
        &self.nodes
    }

    pub fn midpoint(&self, a: usize, b: usize) -> Option<usize> {
        self.midpoints.get(&(a.min(b), a.max(b))).copied()
    }

    /// Consistent nodal forces for a planar exterior face. Return traction
    /// (force per unit area) at vertices on that face and None elsewhere.
    /// Traction is interpolated linearly over each selected triangle.
    pub fn face_load(
        &self,
        traction: impl Fn(Vec3) -> Option<Vec3>,
    ) -> Result<Vec<(usize, Vec3)>, SolverError> {
        let mut loads = Vec::new();
        let mut selected = BTreeSet::new();
        for ids in &self.elements {
            let mut face = [(0, Vec3::ZERO); 3];
            let mut count = 0;
            for &id in &ids[..4] {
                if let Some(t) = traction(self.nodes[id]) {
                    if !t.is_finite() || count == 3 {
                        return Err(SolverError::InvalidInput("invalid planar face traction"));
                    }
                    face[count] = (id, t);
                    count += 1;
                }
            }
            if count != 3 {
                continue;
            }
            let mut key = face.map(|(i, _)| i);
            key.sort_unstable();
            if !selected.insert(key) {
                return Err(SolverError::InvalidInput(
                    "traction selected an interior face",
                ));
            }
            let [a, b, c] = face.map(|(i, _)| self.nodes[i]);
            let area = (b - a).cross(c - a).length_hypot() * 0.5;
            // Integrals of the six P2 triangle basis functions times a linear
            // field. Constant traction goes entirely to the three edge nodes.
            for i in 0..3 {
                let (v, ti) = face[i];
                let (w, tj) = face[(i + 1) % 3];
                let (_, tk) = face[(i + 2) % 3];
                let mid = self.midpoint(v, w).ok_or(SolverError::DimensionMismatch)?;
                loads.push((v, ((ti - tj) + (ti - tk)) * (area / 60.0)));
                loads.push((mid, (ti * 2.0 + tj * 2.0 + tk) * (area / 15.0)));
            }
        }
        if loads.iter().any(|(_, f)| !f.is_finite()) {
            return Err(SolverError::InvalidInput("non-finite face load"));
        }
        if loads.is_empty() {
            return Err(SolverError::InvalidInput("no loaded face"));
        }
        Ok(loads)
    }

    /// Consistent loads for isotropic free strain alpha * (T - reference).
    /// Supply kelvin values on the original linear vertices, not the edge
    /// nodes. A constant temperature increment has no shear contribution.
    pub fn thermal_loads(
        &self,
        youngs: f64,
        nu: f64,
        alpha_per_k: f64,
        reference_k: f64,
        temperatures_k: &[f64],
    ) -> Result<Vec<(usize, Vec3)>, SolverError> {
        if !youngs.is_finite()
            || youngs <= 0.
            || !(-0.9..0.499).contains(&nu)
            || !alpha_per_k.is_finite()
            || !reference_k.is_finite()
            || reference_k <= 0.
            || temperatures_k.len() != self.nodes.len() - self.midpoints.len()
            || temperatures_k.iter().any(|&t| !t.is_finite() || t <= 0.)
        {
            return Err(SolverError::InvalidInput("invalid thermal loading"));
        }
        let factor = youngs * alpha_per_k / (1. - 2. * nu);
        let mut loads: Vec<_> = (0..self.nodes.len()).map(|i| (i, Vec3::ZERO)).collect();
        for ids in &self.elements {
            let (volume, grad) = self.vertex_gradients(ids);
            let delta = std::array::from_fn::<_, 4, _>(|i| temperatures_k[ids[i]] - reference_k);
            let sum = delta.iter().sum::<f64>();
            // Both the P2 shape gradients and P1 temperatures are affine.
            // Integrate their product with int(L_i L_j)=V*(1+delta_ij)/20.
            for v in 0..4 {
                let weight = (sum + delta[v]) * volume * factor / 20.;
                for (&node, g) in ids.iter().zip(grad[v]) {
                    loads[node].1 += g * weight;
                }
            }
        }
        if loads.iter().any(|(_, v)| !v.is_finite()) {
            return Err(SolverError::InvalidInput("non-finite thermal load"));
        }
        Ok(loads)
    }

    /// Assemble the full quadratic stiffness and solve with the existing
    /// sparse Cholesky backend. All constraints and loads use enriched indices.
    pub fn solve(
        &self,
        youngs: f64,
        nu: f64,
        bcs: &[(usize, f64)],
        forces: &[(usize, Vec3)],
        cfg: &FemConfig,
    ) -> Result<Tet10Solution, SolverError> {
        if !youngs.is_finite() || youngs <= 0. || !(-0.9..0.499).contains(&nu) {
            return Err(SolverError::InvalidInput("invalid E or nu"));
        }
        let mu = youngs / (2.0 * (1.0 + nu));
        let lambda = 2.0 * mu * nu / (1.0 - 2.0 * nu);
        let n = 3 * self.nodes.len();
        let mut builder = CsrBuilder::new(n, cfg.max_dofs)?;
        let mut rhs = vec![0.; n];
        for &(node, f) in forces {
            if node >= self.nodes.len() || !f.is_finite() {
                return Err(SolverError::InvalidInput("invalid nodal force"));
            }
            for (i, v) in f.to_array().into_iter().enumerate() {
                rhs[3 * node + i] += v;
            }
        }
        for ids in &self.elements {
            let (volume, grad) = self.vertex_gradients(ids);
            let mut stiffness = [0.; 900];
            // Shape gradients are affine. The exact integral of their outer
            // product uses int(L_i L_j) = volume * (1 + delta_ij) / 20.
            let sum = std::array::from_fn::<_, 10, _>(|i| {
                grad[0][i] + grad[1][i] + grad[2][i] + grad[3][i]
            });
            for g in grad.iter().chain([&sum]) {
                let g = g.map(Vec3::to_array);
                for r in 0..30 {
                    let a = g[r / 3];
                    let i = r % 3;
                    for c in 0..=r {
                        let b = g[c / 3];
                        let j = c % 3;
                        // Isotropic block K_ij = lambda a_i b_j + mu a_j b_i + mu delta_ij a.b
                        let mut v = lambda * a[i] * b[j] + mu * a[j] * b[i];
                        if i == j {
                            v += mu * (a[0] * b[0] + a[1] * b[1] + a[2] * b[2]);
                        }
                        stiffness[30 * r + c] += v;
                    }
                }
            }
            for r in 0..30 {
                for c in 0..=r {
                    stiffness[30 * r + c] *= volume / 20.0;
                    stiffness[30 * c + r] = stiffness[30 * r + c];
                }
            }
            let dofs = std::array::from_fn::<_, 30, _>(|i| 3 * ids[i / 3] + i % 3);
            builder.add_local_matrix(&dofs, &stiffness);
        }
        let (u, reactions_n) = builder.solve_with_reactions(rhs, bcs)?;
        if u.iter().any(|x| !x.is_finite()) {
            return Err(SolverError::InvalidInput("non-finite displacement"));
        }
        // Stress is affine inside a straight-sided P2 element. The convex
        // von Mises norm therefore attains a maximum at a vertex.
        let mut vertex_peaks_pa = vec![0.0_f64; self.nodes.len() - self.midpoints.len()];
        let mut integrated_sq = 0.0;
        let mut total_volume = 0.0;
        for ids in &self.elements {
            let (volume, gradients) = self.vertex_gradients(ids);
            let mut sum = [Vec3::ZERO; 3];
            let mut sq = 0.0;
            for (v, g) in gradients.into_iter().enumerate() {
                let mut du = [Vec3::ZERO; 3];
                for (&id, gradient) in ids.iter().zip(g) {
                    for i in 0..3 {
                        du[i] += gradient * u[3 * id + i];
                    }
                }
                for i in 0..3 {
                    sum[i] += du[i];
                }
                let vm_sq = von_mises_sq(du, mu);
                sq += vm_sq;
                let peak = &mut vertex_peaks_pa[ids[v]];
                *peak = peak.max(vm_sq.sqrt());
            }
            // The squared deviatoric norm is quadratic. Integrate with the
            // same barycentric second moments as K, before any nodal recovery.
            integrated_sq += volume * (sq + von_mises_sq(sum, mu)) / 20.0;
            total_volume += volume;
        }
        let rms_von_mises_pa = (integrated_sq / total_volume).sqrt();
        if !rms_von_mises_pa.is_finite() || !total_volume.is_finite() {
            return Err(SolverError::InvalidInput("non-finite stress or volume"));
        }
        Ok(Tet10Solution {
            displacements: u,
            max_von_mises_pa: vertex_peaks_pa.iter().copied().fold(0.0, f64::max),
            rms_von_mises_pa,
            vertex_peaks_pa,
            reactions_n,
        })
    }

    fn vertex_gradients(&self, ids: &[usize; 10]) -> (f64, [[Vec3; 10]; 4]) {
        let [a, b, c, d] = [ids[0], ids[1], ids[2], ids[3]].map(|i| self.nodes[i]);
        let (e, f, g) = (b - a, c - a, d - a);
        let det = e.dot(f.cross(g));
        let (p, q, r) = (f.cross(g) / det, g.cross(e) / det, e.cross(f) / det);
        let dl = [-(p + q + r), p, q, r];
        // N_i = L_i (2 L_i - 1), N_ij = 4 L_i L_j, evaluated at vertex v.
        let mut grad = [[Vec3::ZERO; 10]; 4];
        for (v, row) in grad.iter_mut().enumerate() {
            for i in 0..4 {
                row[i] = dl[i] * if i == v { 3.0 } else { -1.0 };
            }
            for (k, (i, j)) in EDGES.iter().copied().enumerate() {
                if i == v {
                    row[k + 4] = dl[j] * 4.;
                }
                if j == v {
                    row[k + 4] = dl[i] * 4.;
                }
            }
        }
        (det / 6., grad)
    }
}

// The hydrostatic term cancels out of the deviatoric stress.
fn von_mises_sq([x, y, z]: [Vec3; 3], mu: f64) -> f64 {
    let normal = (x.x - y.y).powi(2) + (y.y - z.z).powi(2) + (z.z - x.x).powi(2);
    let shear = (x.y + y.x).powi(2) + (y.z + z.y).powi(2) + (z.x + x.z).powi(2);
    mu * mu * (2. * normal + 3. * shear)
}

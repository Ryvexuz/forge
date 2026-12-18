//! Heat conduction with per-element materials, Robin convection, prescribed
//! flux, volumetric sources and a fluid-solver wall-flux handoff.
//!
//! The solid is either a 1D bar of linear two-node elements or a `fem`
//! linear tetrahedral mesh. Units are SI (m, K, W).
//!
//! Every reported heat flow is positive into the solid. A Robin face adds
//! `h * (T_inf - T)` per unit area. A prescribed or fluid wall flux adds `q`
//! per unit area.
//!
//! # CFD wall-flux handoff
//!
//! [`WallHeatFlux`] is plain data, so this crate does not depend on a fluid
//! solver. A fluid solver writes one face-averaged flux per solid boundary
//! face, positive from fluid into solid. The solve returns, in the same face
//! order, the area-mean wall temperature and the heat flow through each face
//! ([`WallCoupling`]). That is the usual partitioned Neumann-Dirichlet
//! exchange: flux to the solid, wall temperature back to the fluid. A fluid
//! solver that prefers a Robin exchange passes per-face `h` and `T_inf`
//! through [`CoupledThermalProblem::add_convection`] and reads the heat flow
//! back from [`ThermalSolution::convection_heat_in_w`].
//!
//! Linear elements make the face mean of nodal temperatures the exact area
//! average, so the returned heat flows and the energy balance are exact for
//! the discrete solution.

use crate::{MultiPhysicsConfig, MultiPhysicsError};
use fem::{CsrBuilder, SolverError, TetMesh, Vec3, tet_det6};
use std::collections::BTreeMap;

#[path = "radiation.rs"]
mod radiation;
pub use radiation::{
    NonlinearThermalOptions, NonlinearThermalSolution, RadiativeFace, STEFAN_BOLTZMANN_W_M2_K4,
};

/// Material constants. Density and specific heat are used only by
/// [`CoupledThermalProblem::solve_transient`] and
/// [`CoupledThermalProblem::stored_energy_j`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThermalMaterial {
    pub conductivity_w_m_k: f64,
    pub density_kg_m3: f64,
    pub specific_heat_j_kg_k: f64,
}

impl ThermalMaterial {
    /// A material for steady solves only (no heat capacity).
    #[must_use]
    pub fn conductive(conductivity_w_m_k: f64) -> Self {
        Self {
            conductivity_w_m_k,
            density_kg_m3: 0.0,
            specific_heat_j_kg_k: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ThermalGeometry {
    /// Nodes at strictly increasing `x_m`. Element `e` joins nodes `e` and
    /// `e + 1`. The cross-section is uniform.
    Bar { x_m: Vec<f64>, area_m2: f64 },
    /// Linear tets with positive orientation (`tet_det6 > 0`).
    Tet(TetMesh),
}

/// A boundary face of the solid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BoundaryFace {
    /// The first or last node of a bar. Its area is the bar cross-section.
    BarEnd(usize),
    /// A triangle owned by exactly one tet, in any node order.
    Triangle([usize; 3]),
}

/// Face-averaged heat flux from a fluid solver into the solid, W/m^2.
#[derive(Debug, Clone, PartialEq)]
pub struct WallHeatFlux {
    pub faces: Vec<BoundaryFace>,
    /// One value per face, positive from the fluid into the solid.
    pub q_into_solid_w_m2: Vec<f64>,
}

/// Robin condition: heat into the solid is `h * (ambient - T)` per unit area.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConvectiveFace {
    pub face: BoundaryFace,
    pub h_w_m2_k: f64,
    pub ambient_k: f64,
}

/// What the solid returns to the fluid solver for one [`WallHeatFlux`],
/// in its face order.
#[derive(Debug, Clone, PartialEq)]
pub struct WallCoupling {
    /// Area-mean solid temperature on each face.
    pub wall_temperature_k: Vec<f64>,
    pub area_m2: Vec<f64>,
    /// Heat into the solid through each face, `q * area`.
    pub heat_in_w: Vec<f64>,
}

/// Global energy balance. All flows are positive into the solid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnergyBalance {
    pub source_w: f64,
    pub dirichlet_w: f64,
    pub convection_w: f64,
    pub prescribed_flux_w: f64,
    pub wall_flux_w: f64,
    /// Net Stefan-Boltzmann exchange into the solid. Zero unless the problem
    /// has radiative faces and was solved with
    /// [`CoupledThermalProblem::solve_steady_nonlinear`].
    pub radiation_w: f64,
    /// Rate of increase of stored heat. Zero for steady solves.
    pub storage_rate_w: f64,
    /// `source + dirichlet + convection + flux + wall + radiation - storage`.
    pub residual_w: f64,
    /// `|residual|` over the sum of the magnitudes of all terms.
    pub relative_residual: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThermalSolution {
    /// Zero for steady solves.
    pub time_s: f64,
    pub temperatures_k: Vec<f64>,
    /// Heat supplied at each fixed node, in the order of `fix_temperature`.
    pub dirichlet_heat_in_w: Vec<f64>,
    /// One per `add_convection` call.
    pub convection_heat_in_w: Vec<f64>,
    /// One per `add_heat_flux` call.
    pub flux_heat_in_w: Vec<f64>,
    /// One per `add_wall_heat_flux` call.
    pub walls: Vec<WallCoupling>,
    /// Conductive flux `-k grad T` in each element. A bar uses x only.
    pub element_heat_flux_w_m2: Vec<Vec3>,
    pub energy: EnergyBalance,
}

/// Linear heat conduction problem. Add conditions, then solve.
/// Faces without a condition are insulated.
#[derive(Debug, Clone, PartialEq)]
pub struct CoupledThermalProblem {
    geometry: ThermalGeometry,
    materials: Vec<ThermalMaterial>,
    element_material: Vec<usize>,
    sources: Vec<(usize, f64)>,
    fixed: Vec<(usize, f64)>,
    fluxes: Vec<(BoundaryFace, f64)>,
    convection: Vec<ConvectiveFace>,
    walls: Vec<WallHeatFlux>,
    radiation: Vec<RadiativeFace>,
}

struct Element {
    nodes: Vec<usize>,
    volume: f64,
    grads: Vec<Vec3>,
}

struct Assembly {
    stiffness: Vec<BTreeMap<usize, f64>>,
    capacity: Vec<BTreeMap<usize, f64>>,
    load: Vec<f64>,
    elements: Vec<Element>,
    /// Nodes and area of each convection, flux and wall face.
    convection: Vec<(Vec<usize>, f64)>,
    fluxes: Vec<(Vec<usize>, f64)>,
    walls: Vec<Vec<(Vec<usize>, f64)>>,
}

fn invalid(msg: &'static str) -> MultiPhysicsError {
    MultiPhysicsError::InvalidParams(msg)
}

fn map_solver(err: SolverError) -> MultiPhysicsError {
    match err {
        SolverError::SingularSystem => MultiPhysicsError::SingularSystem,
        SolverError::DofLimitExceeded => MultiPhysicsError::ElementLimitExceeded,
        SolverError::InvalidInput(m) => MultiPhysicsError::InvalidParams(m),
        SolverError::DimensionMismatch => invalid("thermal system dimension mismatch"),
        SolverError::DidNotConverge => invalid("thermal linear solve did not converge"),
    }
}

fn sorted(mut face: [usize; 3]) -> [usize; 3] {
    face.sort_unstable();
    face
}

fn add_local(
    rows: &mut [BTreeMap<usize, f64>],
    nodes: &[usize],
    scale: f64,
    local: impl Fn(usize, usize) -> f64,
) {
    for (i, &a) in nodes.iter().enumerate() {
        for (j, &b) in nodes.iter().enumerate() {
            *rows[a].entry(b).or_insert(0.0) += scale * local(i, j);
        }
    }
}

fn mean(temps: &[f64], nodes: &[usize]) -> f64 {
    nodes.iter().map(|&n| temps[n]).sum::<f64>() / nodes.len() as f64
}

impl CoupledThermalProblem {
    /// `element_material[e]` indexes `materials` for element `e`.
    #[must_use]
    pub fn new(
        geometry: ThermalGeometry,
        materials: Vec<ThermalMaterial>,
        element_material: Vec<usize>,
    ) -> Self {
        Self {
            geometry,
            materials,
            element_material,
            sources: Vec::new(),
            fixed: Vec::new(),
            fluxes: Vec::new(),
            convection: Vec::new(),
            walls: Vec::new(),
            radiation: Vec::new(),
        }
    }

    #[must_use]
    pub fn geometry(&self) -> &ThermalGeometry {
        &self.geometry
    }

    /// Materials indexed by [`Self::element_material`].
    #[must_use]
    pub fn materials(&self) -> &[ThermalMaterial] {
        &self.materials
    }

    /// Material index of each element.
    #[must_use]
    pub fn element_material(&self) -> &[usize] {
        &self.element_material
    }

    #[must_use]
    pub fn node_count(&self) -> usize {
        match &self.geometry {
            ThermalGeometry::Bar { x_m, .. } => x_m.len(),
            ThermalGeometry::Tet(mesh) => mesh.nodes.len(),
        }
    }

    #[must_use]
    pub fn element_count(&self) -> usize {
        match &self.geometry {
            ThermalGeometry::Bar { x_m, .. } => x_m.len().saturating_sub(1),
            ThermalGeometry::Tet(mesh) => mesh.tets.len(),
        }
    }

    /// Node position. A bar node lies on the x axis.
    #[must_use]
    pub fn node_position(&self, node: usize) -> Option<Vec3> {
        match &self.geometry {
            ThermalGeometry::Bar { x_m, .. } => x_m.get(node).map(|&x| Vec3::new(x, 0.0, 0.0)),
            ThermalGeometry::Tet(mesh) => mesh.nodes.get(node).copied(),
        }
    }

    /// Adds a volumetric heat source in W/m^3. Repeated calls accumulate.
    pub fn add_volumetric_source(&mut self, element: usize, w_m3: f64) -> &mut Self {
        self.sources.push((element, w_m3));
        self
    }

    pub fn fix_temperature(&mut self, node: usize, temperature_k: f64) -> &mut Self {
        self.fixed.push((node, temperature_k));
        self
    }

    /// Prescribed heat flux into the solid, W/m^2.
    pub fn add_heat_flux(&mut self, face: BoundaryFace, q_in_w_m2: f64) -> &mut Self {
        self.fluxes.push((face, q_in_w_m2));
        self
    }

    pub fn add_convection(
        &mut self,
        face: BoundaryFace,
        h_w_m2_k: f64,
        ambient_k: f64,
    ) -> &mut Self {
        self.convection.push(ConvectiveFace {
            face,
            h_w_m2_k,
            ambient_k,
        });
        self
    }

    pub fn add_wall_heat_flux(&mut self, wall: WallHeatFlux) -> &mut Self {
        self.walls.push(wall);
        self
    }

    /// All boundary faces. Tet faces are sorted by node id.
    #[must_use]
    pub fn boundary_faces(&self) -> Vec<BoundaryFace> {
        match &self.geometry {
            ThermalGeometry::Bar { x_m, .. } => match x_m.len() {
                0 => Vec::new(),
                1 => vec![BoundaryFace::BarEnd(0)],
                n => vec![BoundaryFace::BarEnd(0), BoundaryFace::BarEnd(n - 1)],
            },
            ThermalGeometry::Tet(mesh) => {
                let mut count = BTreeMap::<[usize; 3], usize>::new();
                for t in &mesh.tets {
                    for skip in 0..4 {
                        let mut face = [0; 3];
                        let mut k = 0;
                        for (i, &n) in t.iter().enumerate() {
                            if i != skip {
                                face[k] = n;
                                k += 1;
                            }
                        }
                        *count.entry(sorted(face)).or_insert(0) += 1;
                    }
                }
                count
                    .into_iter()
                    .filter(|&(_, c)| c == 1)
                    .map(|(f, _)| BoundaryFace::Triangle(f))
                    .collect()
            }
        }
    }

    /// Boundary faces whose centroid satisfies `keep`.
    #[must_use]
    pub fn boundary_faces_where(&self, keep: impl Fn(Vec3) -> bool) -> Vec<BoundaryFace> {
        self.boundary_faces()
            .into_iter()
            .filter(|&face| {
                self.face_geometry(face)
                    .is_ok_and(|(nodes, _)| keep(self.centroid(&nodes)))
            })
            .collect()
    }

    fn centroid(&self, nodes: &[usize]) -> Vec3 {
        let mut c = Vec3::new(0.0, 0.0, 0.0);
        for &n in nodes {
            c += self.node_position(n).unwrap_or(Vec3::new(0.0, 0.0, 0.0));
        }
        c * (1.0 / nodes.len() as f64)
    }

    /// Face area. Errors if the face is not on the boundary.
    pub fn face_area(&self, face: BoundaryFace) -> Result<f64, MultiPhysicsError> {
        self.face_geometry(face).map(|(_, area)| area)
    }

    fn face_geometry(&self, face: BoundaryFace) -> Result<(Vec<usize>, f64), MultiPhysicsError> {
        match (&self.geometry, face) {
            (ThermalGeometry::Bar { x_m, area_m2 }, BoundaryFace::BarEnd(n)) => {
                if x_m.len() < 2 || (n != 0 && n + 1 != x_m.len()) {
                    return Err(invalid("bar face must be an end node"));
                }
                Ok((vec![n], *area_m2))
            }
            (ThermalGeometry::Tet(mesh), BoundaryFace::Triangle(tri)) => {
                if tri.iter().any(|&n| n >= mesh.nodes.len()) {
                    return Err(invalid("face node out of range"));
                }
                let key = sorted(tri);
                if key[0] == key[1] || key[1] == key[2] {
                    return Err(invalid("face has repeated nodes"));
                }
                let owners = mesh
                    .tets
                    .iter()
                    .filter(|t| key.iter().all(|n| t.contains(n)))
                    .count();
                if owners != 1 {
                    return Err(invalid("face is not a boundary face of the mesh"));
                }
                let [a, b, c] = tri.map(|n| mesh.nodes[n]);
                Ok((tri.to_vec(), 0.5 * (b - a).cross(c - a).length()))
            }
            _ => Err(invalid("face kind does not match geometry")),
        }
    }

    fn element(&self, e: usize) -> Result<Element, MultiPhysicsError> {
        match &self.geometry {
            ThermalGeometry::Bar { x_m, area_m2 } => {
                let len = x_m[e + 1] - x_m[e];
                if !(len.is_finite() && len > 0.0) {
                    return Err(invalid("bar nodes must be finite and strictly increasing"));
                }
                Ok(Element {
                    nodes: vec![e, e + 1],
                    volume: area_m2 * len,
                    grads: vec![
                        Vec3::new(-1.0 / len, 0.0, 0.0),
                        Vec3::new(1.0 / len, 0.0, 0.0),
                    ],
                })
            }
            ThermalGeometry::Tet(mesh) => {
                let tet = mesh.tets[e];
                if tet.iter().any(|&n| n >= mesh.nodes.len()) {
                    return Err(invalid("tet node out of range"));
                }
                let det6 = tet_det6(&mesh.nodes, tet);
                if !(det6.is_finite() && det6 > 0.0) {
                    return Err(invalid("tet is inverted or degenerate"));
                }
                let p0 = mesh.nodes[tet[0]];
                let e1 = mesh.nodes[tet[1]] - p0;
                let e2 = mesh.nodes[tet[2]] - p0;
                let e3 = mesh.nodes[tet[3]] - p0;
                let inv = 1.0 / det6;
                let g1 = e2.cross(e3) * inv;
                let g2 = e3.cross(e1) * inv;
                let g3 = e1.cross(e2) * inv;
                let g0 = (g1 + g2 + g3) * -1.0;
                Ok(Element {
                    nodes: tet.to_vec(),
                    volume: det6 / 6.0,
                    grads: vec![g0, g1, g2, g3],
                })
            }
        }
    }

    fn validate_static(&self, limits: &MultiPhysicsConfig) -> Result<usize, MultiPhysicsError> {
        let elems = self.element_count();
        if elems == 0 {
            return Err(invalid("mesh has no elements"));
        }
        if elems > limits.max_elems {
            return Err(MultiPhysicsError::ElementLimitExceeded);
        }
        if let ThermalGeometry::Bar { area_m2, .. } = &self.geometry
            && !(area_m2.is_finite() && *area_m2 > 0.0)
        {
            return Err(invalid("bar area must be finite and positive"));
        }
        if self.materials.is_empty()
            || self.materials.iter().any(|m| {
                !(m.conductivity_w_m_k.is_finite() && m.conductivity_w_m_k > 0.0)
                    || !(m.density_kg_m3.is_finite() && m.density_kg_m3 >= 0.0)
                    || !(m.specific_heat_j_kg_k.is_finite() && m.specific_heat_j_kg_k >= 0.0)
            })
        {
            return Err(invalid(
                "materials need finite k > 0 and finite rho, cp >= 0",
            ));
        }
        if self.element_material.len() != elems
            || self
                .element_material
                .iter()
                .any(|&m| m >= self.materials.len())
        {
            return Err(invalid("element material ids must cover every element"));
        }
        let n = self.node_count();
        if self
            .sources
            .iter()
            .any(|&(e, s)| e >= elems || !s.is_finite())
        {
            return Err(invalid("invalid volumetric source"));
        }
        if self
            .fixed
            .iter()
            .any(|&(node, t)| node >= n || !t.is_finite())
        {
            return Err(invalid("invalid fixed temperature"));
        }
        if self.fluxes.iter().any(|&(_, q)| !q.is_finite()) {
            return Err(invalid("prescribed flux must be finite"));
        }
        if self
            .convection
            .iter()
            .any(|c| !(c.h_w_m2_k.is_finite() && c.h_w_m2_k >= 0.0) || !c.ambient_k.is_finite())
        {
            return Err(invalid("convection needs finite h >= 0 and finite ambient"));
        }
        for wall in &self.walls {
            if wall.faces.len() != wall.q_into_solid_w_m2.len() {
                return Err(invalid("wall flux needs one value per face"));
            }
            if wall.q_into_solid_w_m2.iter().any(|q| !q.is_finite()) {
                return Err(invalid("wall flux must be finite"));
            }
        }
        Ok(n)
    }

    fn assemble(
        &self,
        limits: &MultiPhysicsConfig,
        with_capacity: bool,
    ) -> Result<Assembly, MultiPhysicsError> {
        let n = self.validate_static(limits)?;
        let mut stiffness = vec![BTreeMap::new(); n];
        let mut capacity = vec![BTreeMap::new(); if with_capacity { n } else { 0 }];
        let mut load = vec![0.0; n];
        let mut used = vec![false; n];
        let mut source = vec![0.0; self.element_count()];
        for &(e, s) in &self.sources {
            source[e] += s;
        }
        let mut elements = Vec::with_capacity(self.element_count());
        for (e, &s) in source.iter().enumerate() {
            let el = self.element(e)?;
            let mat = self.materials[self.element_material[e]];
            let nn = el.nodes.len();
            add_local(
                &mut stiffness,
                &el.nodes,
                mat.conductivity_w_m_k * el.volume,
                |i, j| el.grads[i].dot(el.grads[j]),
            );
            if with_capacity {
                // Consistent linear-element capacity: V / ((nn + 1) nn) * (1 + delta_ij).
                let scale = mat.density_kg_m3 * mat.specific_heat_j_kg_k * el.volume
                    / ((nn + 1) * nn) as f64;
                add_local(&mut capacity, &el.nodes, scale, |i, j| {
                    if i == j { 2.0 } else { 1.0 }
                });
            }
            for &node in &el.nodes {
                load[node] += s * el.volume / nn as f64;
                used[node] = true;
            }
            elements.push(el);
        }
        if used.iter().any(|&u| !u) {
            return Err(invalid("every node must belong to an element"));
        }

        let mut convection = Vec::with_capacity(self.convection.len());
        for c in &self.convection {
            let (nodes, area) = self.face_geometry(c.face)?;
            let nn = nodes.len();
            // Consistent face mass: area / ((nn + 1) nn) * (1 + delta_ij); a point face is [area].
            let scale = c.h_w_m2_k * area / ((nn + 1) * nn) as f64;
            add_local(&mut stiffness, &nodes, scale, |i, j| {
                if i == j { 2.0 } else { 1.0 }
            });
            for &node in &nodes {
                load[node] += c.h_w_m2_k * c.ambient_k * area / nn as f64;
            }
            convection.push((nodes, area));
        }
        let mut add_flux =
            |face: BoundaryFace, q: f64| -> Result<(Vec<usize>, f64), MultiPhysicsError> {
                let (nodes, area) = self.face_geometry(face)?;
                for &node in &nodes {
                    load[node] += q * area / nodes.len() as f64;
                }
                Ok((nodes, area))
            };
        let fluxes = self
            .fluxes
            .iter()
            .map(|&(face, q)| add_flux(face, q))
            .collect::<Result<Vec<_>, _>>()?;
        let walls = self
            .walls
            .iter()
            .map(|w| {
                w.faces
                    .iter()
                    .zip(&w.q_into_solid_w_m2)
                    .map(|(&f, &q)| add_flux(f, q))
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Assembly {
            stiffness,
            capacity,
            load,
            elements,
            convection,
            fluxes,
            walls,
        })
    }

    /// Every connected part of the mesh needs a fixed node or a face with
    /// `h > 0`, or the steady problem has no unique solution.
    fn check_anchored(&self, asm: &Assembly) -> Result<(), MultiPhysicsError> {
        self.check_anchored_with(asm, &[])
    }

    /// [`Self::check_anchored`] with `extra` nodes also counted as anchors
    /// (radiative faces, whose tangent `4 eps sigma T^3` is positive).
    fn check_anchored_with(
        &self,
        asm: &Assembly,
        extra: &[usize],
    ) -> Result<(), MultiPhysicsError> {
        let n = asm.load.len();
        let mut parent: Vec<usize> = (0..n).collect();
        fn root(parent: &mut [usize], mut i: usize) -> usize {
            while parent[i] != i {
                parent[i] = parent[parent[i]];
                i = parent[i];
            }
            i
        }
        for el in &asm.elements {
            for &node in &el.nodes[1..] {
                let (a, b) = (root(&mut parent, el.nodes[0]), root(&mut parent, node));
                parent[a] = b;
            }
        }
        let mut anchored = vec![false; n];
        let anchors = self
            .fixed
            .iter()
            .map(|&(node, _)| node)
            .chain(
                self.convection
                    .iter()
                    .zip(&asm.convection)
                    .filter(|(c, _)| c.h_w_m2_k > 0.0)
                    .map(|(_, (nodes, _))| nodes[0]),
            )
            .chain(extra.iter().copied());
        for node in anchors.collect::<Vec<_>>() {
            let r = root(&mut parent, node);
            anchored[r] = true;
        }
        for i in 0..n {
            if !anchored[root(&mut parent, i)] {
                return Err(MultiPhysicsError::SingularSystem);
            }
        }
        Ok(())
    }

    fn post(
        &self,
        asm: &Assembly,
        time_s: f64,
        temps: Vec<f64>,
        dirichlet_heat_in_w: Vec<f64>,
        storage_rate_w: f64,
    ) -> ThermalSolution {
        self.post_with_radiation(asm, time_s, temps, dirichlet_heat_in_w, storage_rate_w, &[])
    }

    /// [`Self::post`] with the net heat into the solid through each radiative
    /// face, which enters the energy balance as `radiation_w`.
    fn post_with_radiation(
        &self,
        asm: &Assembly,
        time_s: f64,
        temps: Vec<f64>,
        dirichlet_heat_in_w: Vec<f64>,
        storage_rate_w: f64,
        radiation_heat_in_w: &[f64],
    ) -> ThermalSolution {
        let convection_heat_in_w: Vec<f64> = self
            .convection
            .iter()
            .zip(&asm.convection)
            .map(|(c, (nodes, area))| c.h_w_m2_k * area * (c.ambient_k - mean(&temps, nodes)))
            .collect();
        let flux_heat_in_w: Vec<f64> = self
            .fluxes
            .iter()
            .zip(&asm.fluxes)
            .map(|(&(_, q), (_, area))| q * area)
            .collect();
        let walls: Vec<WallCoupling> = self
            .walls
            .iter()
            .zip(&asm.walls)
            .map(|(w, faces)| WallCoupling {
                wall_temperature_k: faces.iter().map(|(nodes, _)| mean(&temps, nodes)).collect(),
                area_m2: faces.iter().map(|&(_, a)| a).collect(),
                heat_in_w: faces
                    .iter()
                    .zip(&w.q_into_solid_w_m2)
                    .map(|((_, a), q)| q * a)
                    .collect(),
            })
            .collect();
        let element_heat_flux_w_m2 = asm
            .elements
            .iter()
            .zip(&self.element_material)
            .map(|(el, &m)| {
                let mut grad = Vec3::new(0.0, 0.0, 0.0);
                for (&node, &g) in el.nodes.iter().zip(&el.grads) {
                    grad += g * temps[node];
                }
                grad * -self.materials[m].conductivity_w_m_k
            })
            .collect();
        let mut source = vec![0.0; asm.elements.len()];
        for &(e, s) in &self.sources {
            source[e] += s;
        }
        let source_w: f64 = source
            .iter()
            .zip(&asm.elements)
            .map(|(s, el)| s * el.volume)
            .sum();
        let terms = [
            source_w,
            dirichlet_heat_in_w.iter().sum(),
            convection_heat_in_w.iter().sum(),
            flux_heat_in_w.iter().sum(),
            walls.iter().flat_map(|w| &w.heat_in_w).sum(),
            -storage_rate_w,
            radiation_heat_in_w.iter().sum(),
        ];
        let residual_w: f64 = terms.iter().sum();
        let scale: f64 = source
            .iter()
            .zip(&asm.elements)
            .map(|(s, el)| (s * el.volume).abs())
            .sum::<f64>()
            + dirichlet_heat_in_w.iter().map(|v| v.abs()).sum::<f64>()
            + convection_heat_in_w.iter().map(|v| v.abs()).sum::<f64>()
            + flux_heat_in_w.iter().map(|v| v.abs()).sum::<f64>()
            + walls
                .iter()
                .flat_map(|w| &w.heat_in_w)
                .map(|v| v.abs())
                .sum::<f64>()
            + storage_rate_w.abs()
            + radiation_heat_in_w.iter().map(|v| v.abs()).sum::<f64>();
        let energy = EnergyBalance {
            source_w,
            dirichlet_w: terms[1],
            convection_w: terms[2],
            prescribed_flux_w: terms[3],
            wall_flux_w: terms[4],
            radiation_w: terms[6],
            storage_rate_w,
            residual_w,
            relative_residual: if scale > 0.0 {
                residual_w.abs() / scale
            } else {
                0.0
            },
        };
        ThermalSolution {
            time_s,
            temperatures_k: temps,
            dirichlet_heat_in_w,
            convection_heat_in_w,
            flux_heat_in_w,
            walls,
            element_heat_flux_w_m2,
            energy,
        }
    }

    /// Steady conduction. Fails on radiative faces, which need
    /// [`Self::solve_steady_nonlinear`].
    pub fn solve_steady(
        &self,
        limits: &MultiPhysicsConfig,
    ) -> Result<ThermalSolution, MultiPhysicsError> {
        self.reject_radiation()?;
        let asm = self.assemble(limits, false)?;
        self.check_anchored(&asm)?;
        let (temps, reactions) = self.solve_system(&asm, 0.0, asm.load.clone())?;
        Ok(self.post(&asm, 0.0, temps, reactions, 0.0))
    }

    /// Backward-Euler transient conduction from `initial_k`. Fixed nodes take
    /// their fixed value from the first step. Returns the state after each
    /// step. Every material needs `rho * cp > 0`. Radiative faces are rejected.
    pub fn solve_transient(
        &self,
        limits: &MultiPhysicsConfig,
        initial_k: &[f64],
        dt_s: f64,
        steps: usize,
    ) -> Result<Vec<ThermalSolution>, MultiPhysicsError> {
        if !(dt_s.is_finite() && dt_s > 0.0) || steps == 0 {
            return Err(invalid("transient needs dt > 0 and at least one step"));
        }
        self.reject_radiation()?;
        // Assembly checks that rho and cp are finite and non-negative.
        let asm = self.assemble(limits, true)?;
        if self
            .materials
            .iter()
            .any(|m| m.density_kg_m3 * m.specific_heat_j_kg_k <= 0.0)
        {
            return Err(invalid("transient needs rho * cp > 0 for every material"));
        }
        if initial_k.len() != asm.load.len() || initial_k.iter().any(|t| !t.is_finite()) {
            return Err(invalid("initial temperatures must be finite, one per node"));
        }
        let inv_dt = 1.0 / dt_s;
        let mut old = initial_k.to_vec();
        let mut out = Vec::with_capacity(steps);
        for step in 1..=steps {
            let mut rhs = asm.load.clone();
            for (r, row) in asm.capacity.iter().enumerate() {
                rhs[r] += row.iter().map(|(&c, &m)| m * inv_dt * old[c]).sum::<f64>();
            }
            let (temps, reactions) = self.solve_system(&asm, inv_dt, rhs)?;
            let storage_rate_w: f64 = asm
                .capacity
                .iter()
                .flat_map(|row| row.iter().map(|(&c, &m)| m * (temps[c] - old[c]) * inv_dt))
                .sum();
            old.clone_from(&temps);
            out.push(self.post(&asm, step as f64 * dt_s, temps, reactions, storage_rate_w));
        }
        Ok(out)
    }

    /// Solves `(K + C / dt) T = rhs` with the fixed temperatures. `inv_dt` is
    /// zero for steady solves. Reactions are heat into the solid at fixed nodes.
    fn solve_system(
        &self,
        asm: &Assembly,
        inv_dt: f64,
        rhs: Vec<f64>,
    ) -> Result<(Vec<f64>, Vec<f64>), MultiPhysicsError> {
        let n = rhs.len();
        let mut builder = CsrBuilder::new(n, n).map_err(map_solver)?;
        for (r, row) in asm.stiffness.iter().enumerate() {
            for (&c, &k) in row {
                builder.add_entry(r, c, k);
            }
        }
        for (r, row) in asm.capacity.iter().enumerate() {
            for (&c, &m) in row {
                builder.add_entry(r, c, m * inv_dt);
            }
        }
        builder
            .solve_with_reactions(rhs, &self.fixed)
            .map_err(map_solver)
    }

    /// Stored heat `integral(rho cp T dV)` in J, relative to 0 K.
    pub fn stored_energy_j(&self, temperatures_k: &[f64]) -> Result<f64, MultiPhysicsError> {
        if temperatures_k.len() != self.node_count() {
            return Err(invalid("one temperature per node"));
        }
        let mut total = 0.0;
        for e in 0..self.element_count() {
            let el = self.element(e)?;
            let m = self.materials.get(
                *self
                    .element_material
                    .get(e)
                    .ok_or(invalid("missing element material"))?,
            );
            let m = m.ok_or(invalid("element material out of range"))?;
            total += m.density_kg_m3
                * m.specific_heat_j_kg_k
                * el.volume
                * mean(temperatures_k, &el.nodes);
        }
        Ok(total)
    }
}

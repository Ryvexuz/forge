//! Opt-in coupled 3D thermo-elastic study builder keyed by Gmsh 4.1 surface entity tags.
//!
//! [`GmshThermoElasticBuilder`] bridges [`fem::MshBoundaryImport`] (surface groups imported
//! by entity tag) and [`fem::pressure_traction_faces`] (winding-independent scalar pressure
//! loads) with [`CoupledThermalProblem`] and [`CoupledThermoElasticProblem`].
//!
//! All mesh, surface-group, material, volumetric-source, and boundary-condition invariants
//! are validated before solving. Steady heat conduction is solved via
//! [`CoupledThermalProblem::solve_steady`], and the resulting nodal temperature field drives
//! [`CoupledThermoElasticProblem::solve`] to produce a [`ThermoElasticSolution`]. Units are
//! SI (m, K, W, Pa, N).

use crate::{
    BoundaryFace, CoupledThermalProblem, CoupledThermoElasticProblem, MultiPhysicsConfig,
    MultiPhysicsError, ThermalGeometry, ThermalMaterial, ThermoElasticSolution,
};
use fem::{
    ElasticMaterial, FemConfig, MeshError, MshBoundaryImport, MshSurfaceGroup, PressureLoadError,
    TetMesh, TractionFace, Vec3, pressure_traction_faces,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

/// Thermal boundary condition applied to a Gmsh surface entity group.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MshSurfaceThermalBc {
    /// Prescribes a uniform temperature (K, finite and positive) on every node of the
    /// surface group.
    FixedTemperature { temperature_k: f64 },
    /// Robin convection `q_in = h * (ambient_k - T)` on every triangle of the surface
    /// group, with finite `h_w_m2_k >= 0` and finite `ambient_k > 0`.
    Convection { h_w_m2_k: f64, ambient_k: f64 },
    /// Prescribed heat flux (W/m^2, positive into the solid) on every triangle of the
    /// surface group.
    HeatFlux { q_in_w_m2: f64 },
}

/// Mechanical boundary condition applied to a Gmsh surface entity group.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MshSurfaceMechanicalBc {
    /// Fixes all three displacement components `(u_x, u_y, u_z) = 0` on every node of
    /// the surface group.
    Clamp,
    /// Uniform scalar pressure (Pa, positive pushes into the solid) converted to
    /// winding-independent tractions via [`fem::pressure_traction_faces`].
    InwardPressure { pressure_pa: f64 },
    /// Uniform traction vector (Pa) applied to every triangle of the surface group.
    UniformTraction { traction_pa: Vec3 },
}

/// Reasons [`GmshThermoElasticBuilder::validate`] or [`GmshThermoElasticBuilder::solve`]
/// rejects a study or fails to solve.
#[derive(Debug, Clone, PartialEq)]
pub enum MshStudyError {
    /// The imported tetrahedral mesh failed [`TetMesh::validate`].
    InvalidMesh(MeshError),
    /// Two surface groups in [`MshBoundaryImport::surfaces`] carry the same entity tag.
    DuplicateSurfaceTag(i64),
    /// A surface group has no triangles or no nodes.
    EmptySurfaceGroup(i64),
    /// A surface group violates exterior-boundary or node-list invariants.
    InvalidSurfaceGroup { tag: i64, reason: &'static str },
    /// A boundary condition references a Gmsh surface entity tag absent from the import.
    UnknownSurfaceTag(i64),
    /// More than one thermal boundary condition was assigned to the same surface entity tag.
    DuplicateThermalBc { tag: i64 },
    /// More than one mechanical boundary condition was assigned to the same surface entity tag.
    DuplicateMechanicalBc { tag: i64 },
    /// Two `FixedTemperature` surface groups share a node with different prescribed temperatures.
    ConflictingFixedTemperature {
        node: usize,
        first_k: f64,
        second_k: f64,
    },
    /// A numeric parameter (material constant, reference temperature, BC value, or heat source)
    /// is NaN or infinite.
    NonFiniteInput(&'static str),
    /// A finite parameter is outside its valid physical or index domain.
    InvalidParameter(&'static str),
    /// [`fem::pressure_traction_faces`] rejected an `InwardPressure` surface group.
    PressureLoad(PressureLoadError),
    /// The thermal or thermo-elastic solver returned an error.
    Solve(MultiPhysicsError),
}

impl fmt::Display for MshStudyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMesh(e) => write!(f, "invalid imported tet mesh: {e}"),
            Self::DuplicateSurfaceTag(tag) => {
                write!(f, "duplicate Gmsh surface entity tag {tag} in import")
            }
            Self::EmptySurfaceGroup(tag) => {
                write!(f, "Gmsh surface entity tag {tag} has no triangles or nodes")
            }
            Self::InvalidSurfaceGroup { tag, reason } => {
                write!(f, "invalid Gmsh surface entity tag {tag}: {reason}")
            }
            Self::UnknownSurfaceTag(tag) => {
                write!(f, "unknown Gmsh surface entity tag {tag}")
            }
            Self::DuplicateThermalBc { tag } => {
                write!(
                    f,
                    "duplicate or conflicting thermal boundary condition on surface tag {tag}"
                )
            }
            Self::DuplicateMechanicalBc { tag } => {
                write!(
                    f,
                    "duplicate or conflicting mechanical boundary condition on surface tag {tag}"
                )
            }
            Self::ConflictingFixedTemperature {
                node,
                first_k,
                second_k,
            } => write!(
                f,
                "conflicting fixed temperatures on shared node {node}: {first_k} K vs {second_k} K"
            ),
            Self::NonFiniteInput(what) => write!(f, "non-finite input: {what}"),
            Self::InvalidParameter(msg) => write!(f, "invalid study parameter: {msg}"),
            Self::PressureLoad(e) => write!(f, "invalid inward pressure load: {e}"),
            Self::Solve(e) => write!(f, "coupled thermo-elastic solve failed: {e}"),
        }
    }
}

impl std::error::Error for MshStudyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidMesh(e) => Some(e),
            Self::PressureLoad(e) => Some(e),
            Self::Solve(e) => Some(e),
            _ => None,
        }
    }
}

impl From<MeshError> for MshStudyError {
    fn from(err: MeshError) -> Self {
        Self::InvalidMesh(err)
    }
}

impl From<PressureLoadError> for MshStudyError {
    fn from(err: PressureLoadError) -> Self {
        Self::PressureLoad(err)
    }
}

impl From<MultiPhysicsError> for MshStudyError {
    fn from(err: MultiPhysicsError) -> Self {
        Self::Solve(err)
    }
}

/// Builder for a one-way coupled 3D steady thermo-elastic study on an imported Gmsh 4.1
/// mesh with boundary surface groups.
#[derive(Debug, Clone, PartialEq)]
pub struct GmshThermoElasticBuilder {
    import: MshBoundaryImport,
    thermal_material: ThermalMaterial,
    elastic_material: ElasticMaterial,
    reference_k: f64,
    thermal_bcs: Vec<(i64, MshSurfaceThermalBc)>,
    mechanical_bcs: Vec<(i64, MshSurfaceMechanicalBc)>,
    volumetric_sources: Vec<(usize, f64)>,
    uniform_volumetric_sources: Vec<f64>,
}

struct ValidatedStudy {
    fixed_temps: BTreeMap<usize, f64>,
    convections: Vec<([usize; 3], f64, f64)>,
    heat_fluxes: Vec<([usize; 3], f64)>,
    element_sources: Vec<(usize, f64)>,
    clamped_nodes: BTreeSet<usize>,
    tractions: Vec<TractionFace>,
}

fn sorted_tri(mut tri: [usize; 3]) -> [usize; 3] {
    tri.sort_unstable();
    tri
}

impl GmshThermoElasticBuilder {
    /// Creates a new study builder on `import` with homogeneous `thermal_material`,
    /// `elastic_material`, and stress-free temperature `reference_k` (K).
    #[must_use]
    pub fn new(
        import: MshBoundaryImport,
        thermal_material: ThermalMaterial,
        elastic_material: ElasticMaterial,
        reference_k: f64,
    ) -> Self {
        Self {
            import,
            thermal_material,
            elastic_material,
            reference_k,
            thermal_bcs: Vec::new(),
            mechanical_bcs: Vec::new(),
            volumetric_sources: Vec::new(),
            uniform_volumetric_sources: Vec::new(),
        }
    }

    /// The underlying imported Gmsh mesh and surface groups.
    #[must_use]
    pub fn import(&self) -> &MshBoundaryImport {
        &self.import
    }

    /// The imported tetrahedral mesh.
    #[must_use]
    pub fn mesh(&self) -> &TetMesh {
        &self.import.mesh
    }

    /// The thermal material assigned to every tetrahedron.
    #[must_use]
    pub fn thermal_material(&self) -> ThermalMaterial {
        self.thermal_material
    }

    /// The elastic material assigned to every tetrahedron.
    #[must_use]
    pub fn elastic_material(&self) -> ElasticMaterial {
        self.elastic_material
    }

    /// The stress-free reference temperature in Kelvin.
    #[must_use]
    pub fn reference_k(&self) -> f64 {
        self.reference_k
    }

    /// Assigns a thermal boundary condition to Gmsh surface entity `entity_tag`.
    ///
    /// Assigning more than one thermal boundary condition to the same tag is rejected
    /// during [`Self::validate`] / [`Self::solve`]. Assigning one thermal and one
    /// mechanical boundary condition to the same tag is valid.
    pub fn add_thermal_bc(&mut self, entity_tag: i64, bc: MshSurfaceThermalBc) -> &mut Self {
        self.thermal_bcs.push((entity_tag, bc));
        self
    }

    /// Assigns a mechanical boundary condition to Gmsh surface entity `entity_tag`.
    ///
    /// Assigning more than one mechanical boundary condition to the same tag is rejected
    /// during [`Self::validate`] / [`Self::solve`]. Assigning one thermal and one
    /// mechanical boundary condition to the same tag is valid.
    pub fn add_mechanical_bc(&mut self, entity_tag: i64, bc: MshSurfaceMechanicalBc) -> &mut Self {
        self.mechanical_bcs.push((entity_tag, bc));
        self
    }

    /// Adds a volumetric heat source in W/m^3 to tetrahedron `element`.
    ///
    /// Matches [`CoupledThermalProblem::add_volumetric_source`]: repeated calls accumulate.
    pub fn add_volumetric_source(&mut self, element: usize, w_m3: f64) -> &mut Self {
        self.volumetric_sources.push((element, w_m3));
        self
    }

    /// Adds a uniform volumetric heat source in W/m^3 to every tetrahedron in the mesh.
    ///
    /// Repeated calls accumulate with each other and with per-element sources added via
    /// [`Self::add_volumetric_source`].
    pub fn add_uniform_volumetric_source(&mut self, w_m3: f64) -> &mut Self {
        self.uniform_volumetric_sources.push(w_m3);
        self
    }

    /// Validates the mesh, surface groups, materials, volumetric sources, and all
    /// thermal and mechanical boundary conditions without running the solvers.
    pub fn validate(&self) -> Result<(), MshStudyError> {
        self.validate_and_prepare().map(|_| ())
    }

    /// Validates all inputs, solves steady conduction via
    /// [`CoupledThermalProblem::solve_steady`], feeds the nodal temperature field into
    /// [`CoupledThermoElasticProblem::solve`], and returns [`ThermoElasticSolution`].
    pub fn solve(
        &self,
        thermal_cfg: &MultiPhysicsConfig,
        fem_cfg: &FemConfig,
    ) -> Result<ThermoElasticSolution, MshStudyError> {
        let prepared = self.validate_and_prepare()?;
        let n_tets = self.import.mesh.tets.len();

        let mut thermal = CoupledThermalProblem::new(
            ThermalGeometry::Tet(self.import.mesh.clone()),
            vec![self.thermal_material],
            vec![0; n_tets],
        );
        for (element, w_m3) in prepared.element_sources {
            thermal.add_volumetric_source(element, w_m3);
        }
        for (node, temperature_k) in prepared.fixed_temps {
            thermal.fix_temperature(node, temperature_k);
        }
        for (tri, h_w_m2_k, ambient_k) in prepared.convections {
            thermal.add_convection(BoundaryFace::Triangle(tri), h_w_m2_k, ambient_k);
        }
        for (tri, q_in_w_m2) in prepared.heat_fluxes {
            thermal.add_heat_flux(BoundaryFace::Triangle(tri), q_in_w_m2);
        }

        let thermal_solution = thermal
            .solve_steady(thermal_cfg)
            .map_err(MshStudyError::Solve)?;

        let mut elastic = CoupledThermoElasticProblem::new(
            &thermal,
            vec![self.elastic_material],
            self.reference_k,
        )
        .map_err(MshStudyError::Solve)?;
        for node in prepared.clamped_nodes {
            elastic.clamp_node(node);
        }
        for tf in prepared.tractions {
            elastic.add_traction(tf.nodes, tf.traction_pa);
        }

        elastic
            .solve(&thermal_solution, fem_cfg)
            .map_err(MshStudyError::Solve)
    }

    fn validate_and_prepare(&self) -> Result<ValidatedStudy, MshStudyError> {
        let mesh = &self.import.mesh;
        mesh.validate()?;

        let n_nodes = mesh.nodes.len();
        let n_tets = mesh.tets.len();

        // Build exterior-face ownership table once to validate every imported surface group.
        let mut face_owners: HashMap<[usize; 3], u32> = HashMap::with_capacity(2 * n_tets);
        for &[a, b, c, d] in &mesh.tets {
            for tri in [[a, b, c], [a, b, d], [a, c, d], [b, c, d]] {
                *face_owners.entry(sorted_tri(tri)).or_insert(0) += 1;
            }
        }

        let mut surfaces_by_tag: HashMap<i64, &MshSurfaceGroup> =
            HashMap::with_capacity(self.import.surfaces.len());
        let mut seen_surface_faces: HashMap<[usize; 3], i64> = HashMap::new();

        for group in &self.import.surfaces {
            let tag = group.entity_tag;
            if surfaces_by_tag.insert(tag, group).is_some() {
                return Err(MshStudyError::DuplicateSurfaceTag(tag));
            }
            if group.triangles.is_empty() || group.nodes.is_empty() {
                return Err(MshStudyError::EmptySurfaceGroup(tag));
            }
            let mut derived_nodes = Vec::with_capacity(group.triangles.len() * 3);
            for &tri in &group.triangles {
                if tri.iter().any(|&n| n >= n_nodes) {
                    return Err(MshStudyError::InvalidSurfaceGroup {
                        tag,
                        reason: "triangle references out-of-range node",
                    });
                }
                let key = sorted_tri(tri);
                if key[0] == key[1] || key[1] == key[2] {
                    return Err(MshStudyError::InvalidSurfaceGroup {
                        tag,
                        reason: "triangle repeats a node",
                    });
                }
                if face_owners.get(&key) != Some(&1) {
                    return Err(MshStudyError::InvalidSurfaceGroup {
                        tag,
                        reason: "triangle is not an exterior boundary face of the mesh",
                    });
                }
                if seen_surface_faces.insert(key, tag).is_some() {
                    return Err(MshStudyError::InvalidSurfaceGroup {
                        tag,
                        reason: "duplicate boundary triangle across surface groups",
                    });
                }
                let [p0, p1, p2] = tri.map(|n| mesh.nodes[n]);
                let area = 0.5 * (p1 - p0).cross(p2 - p0).length();
                if !area.is_finite() || area <= 0.0 {
                    return Err(MshStudyError::InvalidSurfaceGroup {
                        tag,
                        reason: "triangle has zero or non-finite area",
                    });
                }
                derived_nodes.extend_from_slice(&tri);
            }
            if group.nodes.iter().any(|&n| n >= n_nodes) {
                return Err(MshStudyError::InvalidSurfaceGroup {
                    tag,
                    reason: "surface node list references out-of-range node",
                });
            }
            derived_nodes.sort_unstable();
            derived_nodes.dedup();
            let mut group_nodes = group.nodes.clone();
            group_nodes.sort_unstable();
            group_nodes.dedup();
            if group_nodes != derived_nodes {
                return Err(MshStudyError::InvalidSurfaceGroup {
                    tag,
                    reason: "surface node list does not match surface triangles",
                });
            }
        }

        self.validate_materials_and_reference()?;
        let element_sources = self.validate_volumetric_sources(n_tets)?;

        // Thermal BCs
        let mut seen_thermal_tags: BTreeSet<i64> = BTreeSet::new();
        let mut fixed_temps: BTreeMap<usize, f64> = BTreeMap::new();
        let mut convections: Vec<([usize; 3], f64, f64)> = Vec::new();
        let mut heat_fluxes: Vec<([usize; 3], f64)> = Vec::new();

        for &(tag, bc) in &self.thermal_bcs {
            let group = *surfaces_by_tag
                .get(&tag)
                .ok_or(MshStudyError::UnknownSurfaceTag(tag))?;
            if !seen_thermal_tags.insert(tag) {
                return Err(MshStudyError::DuplicateThermalBc { tag });
            }
            match bc {
                MshSurfaceThermalBc::FixedTemperature { temperature_k } => {
                    if !temperature_k.is_finite() {
                        return Err(MshStudyError::NonFiniteInput("fixed temperature_k"));
                    }
                    if temperature_k <= 0.0 {
                        return Err(MshStudyError::InvalidParameter(
                            "fixed temperature must be positive kelvin",
                        ));
                    }
                    for &node in &group.nodes {
                        if let Some(&first_k) = fixed_temps.get(&node) {
                            if first_k != temperature_k {
                                return Err(MshStudyError::ConflictingFixedTemperature {
                                    node,
                                    first_k,
                                    second_k: temperature_k,
                                });
                            }
                        } else {
                            fixed_temps.insert(node, temperature_k);
                        }
                    }
                }
                MshSurfaceThermalBc::Convection {
                    h_w_m2_k,
                    ambient_k,
                } => {
                    if !h_w_m2_k.is_finite() {
                        return Err(MshStudyError::NonFiniteInput("convection h_w_m2_k"));
                    }
                    if !ambient_k.is_finite() {
                        return Err(MshStudyError::NonFiniteInput("convection ambient_k"));
                    }
                    if h_w_m2_k < 0.0 {
                        return Err(MshStudyError::InvalidParameter(
                            "convection coefficient h_w_m2_k must be non-negative",
                        ));
                    }
                    if ambient_k <= 0.0 {
                        return Err(MshStudyError::InvalidParameter(
                            "convection ambient_k must be positive kelvin",
                        ));
                    }
                    for &tri in &group.triangles {
                        convections.push((tri, h_w_m2_k, ambient_k));
                    }
                }
                MshSurfaceThermalBc::HeatFlux { q_in_w_m2 } => {
                    if !q_in_w_m2.is_finite() {
                        return Err(MshStudyError::NonFiniteInput("heat flux q_in_w_m2"));
                    }
                    for &tri in &group.triangles {
                        heat_fluxes.push((tri, q_in_w_m2));
                    }
                }
            }
        }

        // Mechanical BCs
        let mut seen_mechanical_tags: BTreeSet<i64> = BTreeSet::new();
        let mut clamped_nodes: BTreeSet<usize> = BTreeSet::new();
        let mut tractions: Vec<TractionFace> = Vec::new();

        for &(tag, bc) in &self.mechanical_bcs {
            let group = *surfaces_by_tag
                .get(&tag)
                .ok_or(MshStudyError::UnknownSurfaceTag(tag))?;
            if !seen_mechanical_tags.insert(tag) {
                return Err(MshStudyError::DuplicateMechanicalBc { tag });
            }
            match bc {
                MshSurfaceMechanicalBc::Clamp => {
                    for &node in &group.nodes {
                        clamped_nodes.insert(node);
                    }
                }
                MshSurfaceMechanicalBc::InwardPressure { pressure_pa } => {
                    if !pressure_pa.is_finite() {
                        return Err(MshStudyError::NonFiniteInput("inward pressure_pa"));
                    }
                    let faces = pressure_traction_faces(mesh, &group.triangles, pressure_pa)?;
                    tractions.extend(faces);
                }
                MshSurfaceMechanicalBc::UniformTraction { traction_pa } => {
                    if !traction_pa.is_finite() {
                        return Err(MshStudyError::NonFiniteInput("uniform traction_pa"));
                    }
                    for &tri in &group.triangles {
                        let [p0, p1, p2] = tri.map(|n| mesh.nodes[n]);
                        let area = 0.5 * (p1 - p0).cross(p2 - p0).length();
                        let nodal_force = traction_pa * (area / 3.0);
                        if !nodal_force.is_finite() {
                            return Err(MshStudyError::NonFiniteInput(
                                "uniform traction nodal load",
                            ));
                        }
                        tractions.push(TractionFace {
                            nodes: tri,
                            traction_pa,
                        });
                    }
                }
            }
        }

        Ok(ValidatedStudy {
            fixed_temps,
            convections,
            heat_fluxes,
            element_sources,
            clamped_nodes,
            tractions,
        })
    }

    fn validate_materials_and_reference(&self) -> Result<(), MshStudyError> {
        let tm = self.thermal_material;
        if !tm.conductivity_w_m_k.is_finite() {
            return Err(MshStudyError::NonFiniteInput("thermal conductivity_w_m_k"));
        }
        if !tm.density_kg_m3.is_finite() {
            return Err(MshStudyError::NonFiniteInput("thermal density_kg_m3"));
        }
        if !tm.specific_heat_j_kg_k.is_finite() {
            return Err(MshStudyError::NonFiniteInput(
                "thermal specific_heat_j_kg_k",
            ));
        }
        if tm.conductivity_w_m_k <= 0.0 || tm.density_kg_m3 < 0.0 || tm.specific_heat_j_kg_k < 0.0 {
            return Err(MshStudyError::InvalidParameter(
                "thermal material needs k > 0 and rho, cp >= 0",
            ));
        }

        let em = self.elastic_material;
        if !em.youngs_pa.is_finite() {
            return Err(MshStudyError::NonFiniteInput("elastic youngs_pa"));
        }
        if !em.poisson.is_finite() {
            return Err(MshStudyError::NonFiniteInput("elastic poisson"));
        }
        if !em.alpha_per_k.is_finite() {
            return Err(MshStudyError::NonFiniteInput("elastic alpha_per_k"));
        }
        if em.youngs_pa <= 0.0 || !(-0.9..0.499).contains(&em.poisson) {
            return Err(MshStudyError::InvalidParameter(
                "elastic material needs E > 0 and nu in [-0.9, 0.499)",
            ));
        }

        if !self.reference_k.is_finite() {
            return Err(MshStudyError::NonFiniteInput("reference_k"));
        }
        if self.reference_k <= 0.0 {
            return Err(MshStudyError::InvalidParameter(
                "reference_k must be positive kelvin",
            ));
        }
        Ok(())
    }

    fn validate_volumetric_sources(
        &self,
        n_tets: usize,
    ) -> Result<Vec<(usize, f64)>, MshStudyError> {
        let mut uniform_total = 0.0_f64;
        for &w_m3 in &self.uniform_volumetric_sources {
            if !w_m3.is_finite() {
                return Err(MshStudyError::NonFiniteInput(
                    "uniform volumetric heat source",
                ));
            }
            uniform_total += w_m3;
            if !uniform_total.is_finite() {
                return Err(MshStudyError::NonFiniteInput(
                    "accumulated uniform volumetric heat source",
                ));
            }
        }

        let mut per_elem = if uniform_total != 0.0 {
            vec![uniform_total; n_tets]
        } else {
            vec![0.0; n_tets]
        };

        for &(elem, w_m3) in &self.volumetric_sources {
            if !w_m3.is_finite() {
                return Err(MshStudyError::NonFiniteInput("volumetric heat source"));
            }
            let Some(slot) = per_elem.get_mut(elem) else {
                return Err(MshStudyError::InvalidParameter(
                    "volumetric source element index out of range",
                ));
            };
            *slot += w_m3;
            if !slot.is_finite() {
                return Err(MshStudyError::NonFiniteInput(
                    "accumulated volumetric heat source",
                ));
            }
        }

        Ok(per_elem
            .into_iter()
            .enumerate()
            .filter(|&(_, q)| q != 0.0)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const STEEL_THERMAL: ThermalMaterial = ThermalMaterial {
        conductivity_w_m_k: 50.0,
        density_kg_m3: 7850.0,
        specific_heat_j_kg_k: 490.0,
    };

    const STEEL_ELASTIC: ElasticMaterial = ElasticMaterial {
        youngs_pa: 200e9,
        poisson: 0.3,
        alpha_per_k: 12e-6,
    };

    const T_REF: f64 = 293.15;

    fn configs() -> (MultiPhysicsConfig, FemConfig) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        (
            MultiPhysicsConfig::load_from_crate_dir(dir).unwrap(),
            FemConfig::load_from_crate_dir(&dir.join("../fem")).unwrap(),
        )
    }

    /// Single positive-volume unit tetrahedron with two tagged exterior faces:
    /// tag 1 = z=0 face [0, 2, 1], tag 2 = y=0 face [0, 1, 3] (sharing nodes 0 and 1).
    fn unit_tet_import() -> MshBoundaryImport {
        let mesh = TetMesh::from_validated(
            vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.0, 1.0, 0.0),
                Vec3::new(0.0, 0.0, 1.0),
            ],
            vec![[0, 1, 2, 3]],
        )
        .unwrap();
        MshBoundaryImport {
            mesh,
            surfaces: vec![
                MshSurfaceGroup {
                    entity_tag: 1,
                    triangles: vec![[0, 2, 1]],
                    nodes: vec![0, 1, 2],
                },
                MshSurfaceGroup {
                    entity_tag: 2,
                    triangles: vec![[0, 1, 3]],
                    nodes: vec![0, 1, 3],
                },
            ],
        }
    }

    #[test]
    fn rejects_unknown_empty_and_duplicate_surface_tags() {
        let mut b =
            GmshThermoElasticBuilder::new(unit_tet_import(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        b.add_thermal_bc(
            99,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: 300.0,
            },
        );
        assert_eq!(b.validate(), Err(MshStudyError::UnknownSurfaceTag(99)));

        let mut empty_import = unit_tet_import();
        empty_import.surfaces.push(MshSurfaceGroup {
            entity_tag: 5,
            triangles: Vec::new(),
            nodes: Vec::new(),
        });
        let b_empty =
            GmshThermoElasticBuilder::new(empty_import, STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        assert_eq!(b_empty.validate(), Err(MshStudyError::EmptySurfaceGroup(5)));

        let mut dup_import = unit_tet_import();
        dup_import.surfaces.push(MshSurfaceGroup {
            entity_tag: 1,
            triangles: vec![[1, 2, 3]],
            nodes: vec![1, 2, 3],
        });
        let b_dup = GmshThermoElasticBuilder::new(dup_import, STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        assert_eq!(b_dup.validate(), Err(MshStudyError::DuplicateSurfaceTag(1)));
    }

    #[test]
    fn rejects_duplicate_bcs_and_conflicting_shared_node_temperatures() {
        let mut dup_th =
            GmshThermoElasticBuilder::new(unit_tet_import(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        dup_th
            .add_thermal_bc(
                1,
                MshSurfaceThermalBc::FixedTemperature {
                    temperature_k: 300.0,
                },
            )
            .add_thermal_bc(1, MshSurfaceThermalBc::HeatFlux { q_in_w_m2: 100.0 });
        assert_eq!(
            dup_th.validate(),
            Err(MshStudyError::DuplicateThermalBc { tag: 1 })
        );

        let mut dup_mech =
            GmshThermoElasticBuilder::new(unit_tet_import(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        dup_mech
            .add_mechanical_bc(
                2,
                MshSurfaceMechanicalBc::InwardPressure { pressure_pa: 1e5 },
            )
            .add_mechanical_bc(
                2,
                MshSurfaceMechanicalBc::InwardPressure { pressure_pa: 2e5 },
            );
        assert_eq!(
            dup_mech.validate(),
            Err(MshStudyError::DuplicateMechanicalBc { tag: 2 })
        );

        // Tags 1 and 2 share nodes 0 and 1. Different fixed temperatures must fail.
        let mut conflict =
            GmshThermoElasticBuilder::new(unit_tet_import(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        conflict
            .add_thermal_bc(
                1,
                MshSurfaceThermalBc::FixedTemperature {
                    temperature_k: 300.0,
                },
            )
            .add_thermal_bc(
                2,
                MshSurfaceThermalBc::FixedTemperature {
                    temperature_k: 350.0,
                },
            );
        assert_eq!(
            conflict.validate(),
            Err(MshStudyError::ConflictingFixedTemperature {
                node: 0,
                first_k: 300.0,
                second_k: 350.0,
            })
        );
    }

    #[test]
    fn shared_nodes_with_matching_temperature_and_adjacent_clamps_solve_cleanly() {
        let (mp_cfg, fem_cfg) = configs();
        let mut b =
            GmshThermoElasticBuilder::new(unit_tet_import(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        b.add_thermal_bc(
            1,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: 320.0,
            },
        )
        .add_thermal_bc(
            2,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: 320.0,
            },
        )
        .add_mechanical_bc(1, MshSurfaceMechanicalBc::Clamp)
        .add_mechanical_bc(2, MshSurfaceMechanicalBc::Clamp);
        let sol = b.solve(&mp_cfg, &fem_cfg).unwrap();
        assert!(
            sol.temperatures_k
                .iter()
                .all(|&t| (t - 320.0).abs() < 1e-12)
        );
        assert!(sol.elastic.displacements.iter().all(|&u| u == 0.0));
        // Uniform temperature with no source has zero physical heat flow, so absolute residual is round-off.
        assert!(sol.thermal_energy.residual_w.abs() < 1e-10);

        // With a volumetric heat source, net heat flow is non-zero and relative energy balance closes.
        b.add_uniform_volumetric_source(6.0e3);
        let sol_src = b.solve(&mp_cfg, &fem_cfg).unwrap();
        assert!(
            sol_src.thermal_energy.relative_residual < 1e-12,
            "{:?}",
            sol_src.thermal_energy
        );
        assert!(sol_src.elastic.displacements.iter().all(|&u| u == 0.0));
    }

    #[test]
    fn rejects_non_finite_parameters() {
        let bad_ref = GmshThermoElasticBuilder::new(
            unit_tet_import(),
            STEEL_THERMAL,
            STEEL_ELASTIC,
            f64::NAN,
        );
        assert!(matches!(
            bad_ref.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut bad_p =
            GmshThermoElasticBuilder::new(unit_tet_import(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        bad_p.add_mechanical_bc(
            2,
            MshSurfaceMechanicalBc::InwardPressure {
                pressure_pa: f64::INFINITY,
            },
        );
        assert!(matches!(
            bad_p.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut bad_src =
            GmshThermoElasticBuilder::new(unit_tet_import(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        bad_src.add_uniform_volumetric_source(f64::NEG_INFINITY);
        assert!(matches!(
            bad_src.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut bad_tr =
            GmshThermoElasticBuilder::new(unit_tet_import(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        bad_tr.add_mechanical_bc(
            2,
            MshSurfaceMechanicalBc::UniformTraction {
                traction_pa: Vec3::new(0.0, f64::NAN, 0.0),
            },
        );
        assert!(matches!(
            bad_tr.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));
    }
}

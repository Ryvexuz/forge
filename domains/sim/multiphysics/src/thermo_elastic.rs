//! One-way thermo-elastic coupling on an unstructured 3D tet mesh.
//!
//! [`CoupledThermoElasticProblem`] takes the tet geometry and the per-element
//! material map of a 3D [`CoupledThermalProblem`] (multi-material conduction
//! with Robin convection and fluid [`WallHeatFlux`](crate::WallHeatFlux)
//! coupling), pairs each thermal material with an [`ElasticMaterial`], and
//! drives [`fem::solve_tet3d_elasticity_general`] with the nodal temperature
//! field of a [`ThermalSolution`]. The thermal strain is
//! `alpha * (T - reference_k)`; mechanical supports, point forces and
//! surface tractions are added here. Units are SI (m, K, Pa, N).
//!
//! The coupling is one-way: thermal expansion does not change conduction.
//! [`ThermalBox`](crate::ThermalBox) and the thermal solver are untouched.

use crate::{
    CoupledThermalProblem, EnergyBalance, MultiPhysicsError, ThermalGeometry, ThermalSolution,
};
use fem::{
    ElasticMaterial, FemConfig, SolverError, TetElasticProblem, TetElasticSolution, TetMesh,
    ThermalStrainLoad, TractionFace, Vec3, solve_tet3d_elasticity_general,
};

/// Mechanical problem on the tet mesh of a 3D [`CoupledThermalProblem`].
#[derive(Debug, Clone, PartialEq)]
pub struct CoupledThermoElasticProblem {
    mesh: TetMesh,
    materials: Vec<ElasticMaterial>,
    element_material: Vec<usize>,
    reference_k: f64,
    /// `(node, axis, value_m)`.
    supports: Vec<(usize, usize, f64)>,
    nodal_forces: Vec<(usize, Vec3)>,
    tractions: Vec<TractionFace>,
}

/// Temperatures and thermal energy balance that drove the solve, with the
/// elastic solution (displacements, reactions, equilibrium residuals, stresses).
#[derive(Debug, Clone, PartialEq)]
pub struct ThermoElasticSolution {
    pub temperatures_k: Vec<f64>,
    pub reference_k: f64,
    pub thermal_energy: EnergyBalance,
    pub elastic: TetElasticSolution,
}

fn invalid(msg: &'static str) -> MultiPhysicsError {
    MultiPhysicsError::InvalidParams(msg)
}

fn map_solver(err: SolverError) -> MultiPhysicsError {
    match err {
        SolverError::SingularSystem => MultiPhysicsError::SingularSystem,
        SolverError::DofLimitExceeded => MultiPhysicsError::ElementLimitExceeded,
        SolverError::InvalidInput(m) => MultiPhysicsError::InvalidParams(m),
        SolverError::DimensionMismatch => invalid("elastic system dimension mismatch"),
        SolverError::DidNotConverge => invalid("elastic linear solve did not converge"),
    }
}

impl CoupledThermoElasticProblem {
    /// `elastic_materials[i]` is the elastic counterpart of thermal material
    /// `i`, so the thermal element-to-material map is reused unchanged.
    /// `reference_k` is the stress-free temperature.
    ///
    /// Fails for a bar geometry, a material count mismatch, invalid
    /// `(E, nu, alpha)` or a non-positive or non-finite reference temperature.
    pub fn new(
        thermal: &CoupledThermalProblem,
        elastic_materials: Vec<ElasticMaterial>,
        reference_k: f64,
    ) -> Result<Self, MultiPhysicsError> {
        let ThermalGeometry::Tet(mesh) = thermal.geometry() else {
            return Err(invalid("thermo-elastic coupling needs a 3D tet geometry"));
        };
        if elastic_materials.len() != thermal.materials().len() {
            return Err(invalid("one elastic material per thermal material"));
        }
        if elastic_materials.iter().any(|m| {
            !(m.youngs_pa.is_finite() && m.youngs_pa > 0.0)
                || !(m.poisson.is_finite() && (-0.9..0.499).contains(&m.poisson))
                || !m.alpha_per_k.is_finite()
        }) {
            return Err(invalid("invalid E, nu or alpha"));
        }
        if !(reference_k.is_finite() && reference_k > 0.0) {
            return Err(invalid(
                "reference temperature must be finite and positive kelvin",
            ));
        }
        let element_material = thermal.element_material().to_vec();
        if element_material.len() != mesh.tets.len()
            || element_material
                .iter()
                .any(|&m| m >= elastic_materials.len())
        {
            return Err(invalid(
                "thermal element material map does not match the mesh",
            ));
        }
        Ok(Self {
            mesh: mesh.clone(),
            materials: elastic_materials,
            element_material,
            reference_k,
            supports: Vec::new(),
            nodal_forces: Vec::new(),
            tractions: Vec::new(),
        })
    }

    #[must_use]
    pub fn mesh(&self) -> &TetMesh {
        &self.mesh
    }

    #[must_use]
    pub fn materials(&self) -> &[ElasticMaterial] {
        &self.materials
    }

    #[must_use]
    pub fn reference_k(&self) -> f64 {
        self.reference_k
    }

    /// Prescribes displacement component `axis` (0 = x, 1 = y, 2 = z) of `node`, m.
    pub fn fix_displacement(&mut self, node: usize, axis: usize, value_m: f64) -> &mut Self {
        // Out-of-range nodes and axes are kept and rejected by `solve`.
        self.supports.push((node, axis, value_m));
        self
    }

    /// Fixes all three displacement components of `node` to zero.
    pub fn clamp_node(&mut self, node: usize) -> &mut Self {
        for axis in 0..3 {
            self.fix_displacement(node, axis, 0.0);
        }
        self
    }

    pub fn add_nodal_force(&mut self, node: usize, force_n: Vec3) -> &mut Self {
        self.nodal_forces.push((node, force_n));
        self
    }

    /// Uniform traction (Pa) on a boundary triangle.
    pub fn add_traction(&mut self, nodes: [usize; 3], traction_pa: Vec3) -> &mut Self {
        self.tractions.push(TractionFace { nodes, traction_pa });
        self
    }

    /// Solves for the displacements and stresses caused by `thermal`'s
    /// temperature field plus the mechanical loads.
    ///
    /// Fails closed on a temperature field of the wrong length or with
    /// non-finite or non-positive kelvin values, an out-of-range support
    /// axis, and supports that leave a rigid-body mode free
    /// ([`MultiPhysicsError::SingularSystem`]).
    pub fn solve(
        &self,
        thermal: &ThermalSolution,
        cfg: &FemConfig,
    ) -> Result<ThermoElasticSolution, MultiPhysicsError> {
        let temps = &thermal.temperatures_k;
        if temps.len() != self.mesh.nodes.len() {
            return Err(invalid(
                "thermal solution must have one temperature per mesh node",
            ));
        }
        if temps.iter().any(|t| !(t.is_finite() && *t > 0.0)) {
            return Err(invalid("temperatures must be finite and positive kelvin"));
        }
        if self
            .supports
            .iter()
            .any(|&(node, axis, _)| node >= self.mesh.nodes.len() || axis > 2)
        {
            return Err(invalid("support node or axis out of range"));
        }
        let dirichlet: Vec<(usize, f64)> = self
            .supports
            .iter()
            .map(|&(node, axis, value)| (3 * node + axis, value))
            .collect();
        let problem = TetElasticProblem {
            mesh: &self.mesh,
            materials: &self.materials,
            element_material: &self.element_material,
            dirichlet: &dirichlet,
            nodal_forces: &self.nodal_forces,
            tractions: &self.tractions,
            thermal: Some(ThermalStrainLoad {
                temperatures_k: temps,
                reference_k: self.reference_k,
            }),
        };
        let elastic = solve_tet3d_elasticity_general(&problem, cfg).map_err(map_solver)?;
        Ok(ThermoElasticSolution {
            temperatures_k: temps.clone(),
            reference_k: self.reference_k,
            thermal_energy: thermal.energy,
            elastic,
        })
    }
}

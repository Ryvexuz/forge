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
    CoupledThermalProblem, EnergyBalance, MultiPhysicsConfig, MultiPhysicsError, ThermalGeometry,
    ThermalSolution,
};
use fem::{
    ElasticMaterial, FemConfig, PreparedTetElastic, SolverError, TetElasticProblem,
    TetElasticSolution, TetMesh, ThermalStrainLoad, TractionFace, Vec3,
    solve_tet3d_elasticity_general,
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

/// Peaks of one step of [`CoupledThermoElasticProblem::solve_transient`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThermoElasticTransientStep {
    pub time_s: f64,
    /// Highest and lowest nodal temperature, K.
    pub peak_temperature_k: f64,
    pub min_temperature_k: f64,
    /// Largest nodal displacement magnitude, m.
    pub peak_displacement_m: f64,
    /// Largest element von Mises stress, Pa.
    pub peak_von_mises_pa: f64,
    /// Largest magnitude of any element Cauchy stress component, Pa.
    pub peak_abs_stress_pa: f64,
    /// Thermal energy balance of the step (includes heat storage).
    pub thermal_energy: EnergyBalance,
}

/// Quasi-static thermo-elastic response along a backward-Euler thermal
/// transient, with the envelope over all steps.
#[derive(Debug, Clone, PartialEq)]
pub struct ThermoElasticTransientHistory {
    /// One entry per thermal step, in time order.
    pub steps: Vec<ThermoElasticTransientStep>,
    /// Envelope maxima over all steps and the time each first occurred.
    pub peak_temperature_k: f64,
    pub peak_temperature_time_s: f64,
    pub peak_displacement_m: f64,
    pub peak_displacement_time_s: f64,
    pub peak_von_mises_pa: f64,
    pub peak_von_mises_time_s: f64,
    pub peak_abs_stress_pa: f64,
    /// Full solution at the last step.
    pub final_solution: ThermoElasticSolution,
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

    /// Steps `thermal` with
    /// [`CoupledThermalProblem::solve_transient`] from `initial_k` and solves
    /// the quasi-static elastic problem at every step (inertia neglected),
    /// recording per-step and envelope peaks.
    ///
    /// `thermal` must have the same tet mesh and element material map this
    /// problem was built from. Thermal and elastic input errors fail closed
    /// as in the underlying solvers.
    pub fn solve_transient(
        &self,
        thermal: &CoupledThermalProblem,
        limits: &MultiPhysicsConfig,
        cfg: &FemConfig,
        initial_k: &[f64],
        dt_s: f64,
        steps: usize,
    ) -> Result<ThermoElasticTransientHistory, MultiPhysicsError> {
        match thermal.geometry() {
            ThermalGeometry::Tet(mesh) if *mesh == self.mesh => {}
            _ => {
                return Err(invalid(
                    "thermal problem mesh differs from the elastic mesh",
                ));
            }
        }
        if thermal.element_material() != self.element_material.as_slice() {
            return Err(invalid(
                "thermal element material map differs from the elastic one",
            ));
        }
        let states = thermal.solve_transient(limits, initial_k, dt_s, steps)?;
        let first = states
            .first()
            .ok_or(invalid("transient produced no steps"))?;
        if first.temperatures_k.len() != self.mesh.nodes.len() {
            return Err(invalid(
                "thermal solution must have one temperature per mesh node",
            ));
        }
        if first
            .temperatures_k
            .iter()
            .any(|t| !(t.is_finite() && *t > 0.0))
        {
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
        let base_problem = TetElasticProblem {
            mesh: &self.mesh,
            materials: &self.materials,
            element_material: &self.element_material,
            dirichlet: &dirichlet,
            nodal_forces: &self.nodal_forces,
            tractions: &self.tractions,
            thermal: None,
        };
        let prepared = PreparedTetElastic::prepare(&base_problem, cfg).map_err(map_solver)?;

        let mut out = Vec::with_capacity(states.len());
        let mut last_elastic = None;
        let mut last_state: Option<&ThermalSolution> = None;
        for state in &states {
            let temps = &state.temperatures_k;
            if temps.len() != self.mesh.nodes.len() {
                return Err(invalid(
                    "thermal solution must have one temperature per mesh node",
                ));
            }
            if temps.iter().any(|t| !(t.is_finite() && *t > 0.0)) {
                return Err(invalid("temperatures must be finite and positive kelvin"));
            }
            let el = prepared
                .solve_with_thermal(Some(ThermalStrainLoad {
                    temperatures_k: temps,
                    reference_k: self.reference_k,
                }))
                .map_err(map_solver)?;
            out.push(ThermoElasticTransientStep {
                time_s: state.time_s,
                peak_temperature_k: temps.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                min_temperature_k: temps.iter().copied().fold(f64::INFINITY, f64::min),
                peak_displacement_m: (0..self.mesh.nodes.len())
                    .map(|n| el.displacement(n).length())
                    .fold(0.0, f64::max),
                peak_von_mises_pa: el.element_von_mises_pa.iter().copied().fold(0.0, f64::max),
                peak_abs_stress_pa: el
                    .element_stress_pa
                    .iter()
                    .flatten()
                    .map(|c| c.abs())
                    .fold(0.0, f64::max),
                thermal_energy: state.energy,
            });
            last_elastic = Some(el);
            last_state = Some(state);
        }
        let last_state = last_state.ok_or(invalid("transient produced no steps"))?;
        let final_solution = ThermoElasticSolution {
            temperatures_k: last_state.temperatures_k.clone(),
            reference_k: self.reference_k,
            thermal_energy: last_state.energy,
            elastic: last_elastic.ok_or(invalid("transient produced no steps"))?,
        };
        let envelope = |key: fn(&ThermoElasticTransientStep) -> f64| {
            out.iter().fold((f64::NEG_INFINITY, 0.0), |(best, t), s| {
                if key(s) > best {
                    (key(s), s.time_s)
                } else {
                    (best, t)
                }
            })
        };
        let (peak_temperature_k, peak_temperature_time_s) = envelope(|s| s.peak_temperature_k);
        let (peak_displacement_m, peak_displacement_time_s) = envelope(|s| s.peak_displacement_m);
        let (peak_von_mises_pa, peak_von_mises_time_s) = envelope(|s| s.peak_von_mises_pa);
        let (peak_abs_stress_pa, _) = envelope(|s| s.peak_abs_stress_pa);
        Ok(ThermoElasticTransientHistory {
            steps: out,
            peak_temperature_k,
            peak_temperature_time_s,
            peak_displacement_m,
            peak_displacement_time_s,
            peak_von_mises_pa,
            peak_von_mises_time_s,
            peak_abs_stress_pa,
            final_solution,
        })
    }
}

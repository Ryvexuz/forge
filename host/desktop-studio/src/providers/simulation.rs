//! `simulation.fem` providers (`fem_direct_factor`, `fem_nonlinear_nedo`) and FEM studio helpers.

use std::collections::BTreeMap;

use agent_api::{
    AgentError, CapabilityContract, CapabilityOutcome, CapabilityProvider, ContractParameter,
    OutputFieldSpec, OutputShapeSpec, ProviderRegistry, ValidatedParams,
};
use asset_db::AssetKind;
use fem::{
    CsrBuilder, FemConfig, HyperelasticModel, NonlinearFemConfig, NonlinearFemResult, TetMesh,
    Vec3 as FemVec3, cantilever_fundamental_omega1, solve_cantilever_beam, solve_tet3d_elasticity,
    solve_tet3d_nonlinear_nedo,
};
use live_link::{FemAnalysisPayload, LiveDocument, MaterialSpec, SpatialFrame};
use crate::studio_shell::SimStudioState;

use super::contract_from_registry;

pub fn register(reg: &mut ProviderRegistry) {
    reg.register(Box::new(FemDirectFactorProvider::new()))
        .expect("register simulation.fem/fem_direct_factor");
    reg.register(Box::new(FemNonlinearNedoProvider::new()))
        .expect("register simulation.fem/fem_nonlinear_nedo");
}

pub fn default_fem_config() -> FemConfig {
    FemConfig {
        max_config_bytes: 65_536,
        max_dofs: 50_000,
        cg_max_iters: 10_000,
        cg_tol: 1.0e-10,
        deflection_tol_rel: 0.02,
        modal_tol_rel: 0.02,
        run_id: "desktop_studio".to_string(),
        artifact_subdir: "fem".to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct FemPipelineResult {
    pub asset_uri: String,
    pub max_deflection_m: f64,
    pub beam_tip_deflection_m: f64,
    pub tet_max_deflection_m: f64,
    pub max_von_mises_pa: f64,
    pub safety_factor: f64,
    pub natural_freq_hz: f64,
    pub tet_count: usize,
    pub dof_count: usize,
}

/// Runs a real 3D tetrahedral linear elasticity solve + Euler-Bernoulli CSR beam + modal solve
/// via `domains/sim/fem`, updates `SimStudioState`, and publishes `FemAnalysisPayload` to `LiveDocument`.
pub fn execute_real_fem_solve(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
) -> Result<FemPipelineResult, String> {
    let mut mat = MaterialSpec::structural_steel();
    mat.youngs_modulus_pa = f64::from(sim.stiffness_gpa) * 1.0e9;
    execute_real_fem_solve_with_spec(
        sim,
        doc,
        "sim_cantilever",
        [f64::from(sim.length_m), 0.14_f64, 0.10_f64],
        &mat,
    )
}

/// Runs 3D tetrahedral + Euler-Bernoulli FEM using explicit `[length_m, height_m, width_m]`
/// in `SpatialFrame::fem_meters_yup()` (`Y-up` bending) and explicit material properties.
pub fn execute_real_fem_solve_with_spec(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
    part_id: &str,
    dims_fem_m: [f64; 3],
    material: &MaterialSpec,
) -> Result<FemPipelineResult, String> {
    let cfg = default_fem_config();
    let force_n = f64::from(sim.load_kn) * 1000.0;
    let e_pa = material.youngs_modulus_pa;
    let l_m = dims_fem_m[0];
    let h_m = dims_fem_m[1];
    let b_m = dims_fem_m[2];
    if ![l_m, h_m, b_m, e_pa]
        .into_iter()
        .all(|v| v.is_finite() && v > 0.0)
    {
        return Err(
            "FEM geometry dimensions and Young's modulus must be positive finite values".into(),
        );
    }
    let nu = material.poisson_ratio;
    let rho = material.density_kg_m3;
    let yield_pa = material.yield_strength_pa;
    let inertia_z = (b_m * h_m * h_m * h_m) / 12.0;

    let nx = 8usize;
    let ny = 2usize;
    let nz = 2usize;
    let mesh = TetMesh::structured_box(l_m, h_m, b_m, nx, ny, nz);
    let idx = |i: usize, j: usize, k: usize| (k * (ny + 1) + j) * (nx + 1) + i;

    let mut dirichlet: Vec<(usize, f64)> = Vec::new();
    let mut forces: Vec<(usize, FemVec3)> = Vec::new();
    match sim.preset_idx % 3 {
        0 => {
            for k in 0..=nz {
                for j in 0..=ny {
                    let nid = idx(0, j, k);
                    dirichlet.push((nid * 3, 0.0));
                    dirichlet.push((nid * 3 + 1, 0.0));
                    dirichlet.push((nid * 3 + 2, 0.0));
                }
            }
            let tip_nodes = (ny + 1) * (nz + 1);
            let f_per = -force_n / (tip_nodes as f64);
            for k in 0..=nz {
                for j in 0..=ny {
                    let nid = idx(nx, j, k);
                    forces.push((nid, FemVec3::new(0.0, f_per, 0.0)));
                }
            }
        }
        1 => {
            for k in 0..=nz {
                let n0 = idx(0, 0, k);
                dirichlet.push((n0 * 3, 0.0));
                dirichlet.push((n0 * 3 + 1, 0.0));
                dirichlet.push((n0 * 3 + 2, 0.0));
                let n1 = idx(nx, 0, k);
                dirichlet.push((n1 * 3 + 1, 0.0));
            }
            let mid_i = nx / 2;
            let f_per = -force_n / ((nz + 1) as f64);
            for k in 0..=nz {
                forces.push((idx(mid_i, ny, k), FemVec3::new(0.0, f_per, 0.0)));
            }
        }
        _ => {
            for k in 0..=nz {
                for j in 0..=ny {
                    let nid = idx(0, j, k);
                    dirichlet.push((nid * 3, 0.0));
                    dirichlet.push((nid * 3 + 1, 0.0));
                    dirichlet.push((nid * 3 + 2, 0.0));
                }
            }
            let tip_nodes = (ny + 1) * (nz + 1);
            let f_per = -force_n / (tip_nodes as f64);
            for k in 0..=nz {
                for j in 0..=ny {
                    let nid = idx(nx, j, k);
                    forces.push((nid, FemVec3::new(f_per * 0.25, f_per * 0.5, 0.0)));
                }
            }
        }
    }

    let u3d = solve_tet3d_elasticity(&mesh, e_pa, nu, &dirichlet, &forces, &cfg)
        .map_err(|e| format!("fem solve_tet3d_elasticity failed: {e}"))?;
    let max_deflection_3d_m = (0..mesh.nodes.len())
        .map(|n| u3d[n * 3 + 1].abs())
        .fold(0.0_f64, f64::max);

    let max_von_mises_pa = compute_max_tet_von_mises(&mesh, &u3d, e_pa, nu);

    let beam_u = solve_cantilever_beam(l_m, e_pa, inertia_z, -force_n, 16, &cfg)
        .map_err(|e| format!("fem solve_cantilever_beam failed: {e}"))?;
    let beam_tip_def_m = beam_u[2 * 16].abs();
    let omega1 = cantilever_fundamental_omega1(l_m, e_pa, inertia_z, rho * b_m * h_m, 16)
        .map_err(|e| format!("fem cantilever_fundamental_omega1 failed: {e}"))?;
    let natural_freq_hz = (omega1 / (2.0 * std::f64::consts::PI)).max(1.0);

    let effective_def_m = if sim.preset_idx.is_multiple_of(3) {
        max_deflection_3d_m.max(beam_tip_def_m)
    } else {
        max_deflection_3d_m
    };

    let mut profile_y = [0.0_f32; 16];
    let norm = max_deflection_3d_m.max(1e-12);
    for (p_idx, slot) in profile_y.iter_mut().enumerate() {
        let i = (p_idx * nx) / 15;
        let nid = idx(i, ny / 2, nz / 2);
        *slot = (u3d[nid * 3 + 1].abs() / norm).clamp(0.0, 1.0) as f32;
    }

    let stress_mpa = (max_von_mises_pa / 1.0e6).max(0.01);
    let safety_factor = (yield_pa / max_von_mises_pa.max(1.0)).clamp(0.05, 99.9);
    sim.apply_real_fem_solution(
        (effective_def_m * 1000.0) as f32,
        stress_mpa as f32,
        safety_factor as f32,
        natural_freq_hz as f32,
        profile_y,
        "FEM 3D TET + CSR",
    );

    if doc.get_part(part_id).is_none() {
        let _ = doc
            .publish_cad_part_in_frame(
                part_id,
                [l_m, h_m, b_m],
                SpatialFrame::fem_meters_yup(),
                material.clone(),
                mesh.nodes.len(),
                mesh.tets.len() * 4,
            )
            .map_err(|e| e.to_string())?;
    }
    let _ = doc
        .attach_fem_result(
            part_id,
            FemAnalysisPayload {
                max_von_mises_pa,
                safety_factor,
                max_displacement_m: effective_def_m,
                natural_freq_hz,
            },
        )
        .map_err(|e| e.to_string())?;

    let payload = format!(
        "{{\"part_id\":\"{}\",\"preset\":\"{}\",\"solver\":\"FEM 3D TET + CSR\",\"dims_m\":[{:.6},{:.6},{:.6}],\"tets\":{},\"dofs\":{},\"load_kn\":{:.4},\"E_gpa\":{:.3},\"nu\":{:.4},\"rho\":{:.1},\"yield_mpa\":{:.2},\"deflection_mm\":{:.6},\"beam_tip_deflection_mm\":{:.6},\"tet_max_deflection_mm\":{:.6},\"stress_mpa\":{:.4},\"sf\":{:.4},\"natural_freq_hz\":{:.3}}}",
        part_id,
        sim.preset_name(),
        l_m,
        h_m,
        b_m,
        mesh.tets.len(),
        mesh.nodes.len() * 3,
        sim.load_kn,
        e_pa / 1.0e9,
        nu,
        rho,
        yield_pa / 1.0e6,
        sim.max_deflection_mm,
        beam_tip_def_m * 1000.0,
        max_deflection_3d_m * 1000.0,
        sim.max_stress_mpa,
        sim.safety_factor,
        sim.natural_freq_hz,
    );
    let uri = if part_id == "sim_cantilever" {
        "sim://fem/beam_solution.json".to_string()
    } else {
        format!("sim://fem/{part_id}_solution.json")
    };
    let mut meta = BTreeMap::new();
    meta.insert("format".into(), "fem_json".into());
    meta.insert("part_id".into(), part_id.to_string());
    meta.insert("engine".into(), "fem::solve_tet3d_elasticity".into());
    meta.insert("preset".into(), sim.preset_name().to_string());
    meta.insert("solver".into(), sim.solver_label.clone());
    let fem_json_id = doc
        .db
        .upsert(&uri, AssetKind::Generic, payload.into_bytes(), meta);
    if let Some(cad_rec) = doc.get_part(part_id) {
        let _ = doc.db.add_dependency(fem_json_id, cad_rec.asset_id);
    }

    Ok(FemPipelineResult {
        asset_uri: uri,
        max_deflection_m: effective_def_m,
        beam_tip_deflection_m: beam_tip_def_m,
        tet_max_deflection_m: max_deflection_3d_m,
        max_von_mises_pa,
        safety_factor,
        natural_freq_hz,
        tet_count: mesh.tets.len(),
        dof_count: mesh.nodes.len() * 3,
    })
}

fn compute_max_tet_von_mises(mesh: &TetMesh, u: &[f64], youngs: f64, poisson: f64) -> f64 {
    let lam = youngs * poisson / ((1.0 + poisson) * (1.0 - 2.0 * poisson));
    let mu = youngs / (2.0 * (1.0 + poisson));
    let mut max_vm = 0.0_f64;

    for &tet in &mesh.tets {
        let p0 = mesh.nodes[tet[0]];
        let e1 = mesh.nodes[tet[1]] - p0;
        let e2 = mesh.nodes[tet[2]] - p0;
        let e3 = mesh.nodes[tet[3]] - p0;
        let det6 = e1.dot(e2.cross(e3));
        if det6.abs() <= 1e-18 {
            continue;
        }
        let inv6 = 1.0 / det6;
        let g1 = FemVec3::new(
            (e2.y * e3.z - e2.z * e3.y) * inv6,
            (e2.z * e3.x - e2.x * e3.z) * inv6,
            (e2.x * e3.y - e2.y * e3.x) * inv6,
        );
        let g2 = FemVec3::new(
            (e3.y * e1.z - e3.z * e1.y) * inv6,
            (e3.z * e1.x - e3.x * e1.z) * inv6,
            (e3.x * e1.y - e3.y * e1.x) * inv6,
        );
        let g3 = FemVec3::new(
            (e1.y * e2.z - e1.z * e2.y) * inv6,
            (e1.z * e2.x - e1.x * e2.z) * inv6,
            (e1.x * e2.y - e1.y * e2.x) * inv6,
        );
        let g0 = FemVec3::new(
            -(g1.x + g2.x + g3.x),
            -(g1.y + g2.y + g3.y),
            -(g1.z + g2.z + g3.z),
        );
        let grads = [g0, g1, g2, g3];

        let mut exx = 0.0;
        let mut eyy = 0.0;
        let mut ezz = 0.0;
        let mut gxy = 0.0;
        let mut gyz = 0.0;
        let mut gxz = 0.0;
        for (a, &g) in grads.iter().enumerate() {
            let ux = u[tet[a] * 3];
            let uy = u[tet[a] * 3 + 1];
            let uz = u[tet[a] * 3 + 2];
            exx += g.x * ux;
            eyy += g.y * uy;
            ezz += g.z * uz;
            gxy += g.y * ux + g.x * uy;
            gyz += g.z * uy + g.y * uz;
            gxz += g.z * ux + g.x * uz;
        }
        let tr = exx + eyy + ezz;
        let sxx = lam * tr + 2.0 * mu * exx;
        let syy = lam * tr + 2.0 * mu * eyy;
        let szz = lam * tr + 2.0 * mu * ezz;
        let sxy = mu * gxy;
        let syz = mu * gyz;
        let sxz = mu * gxz;

        let vm = (0.5
            * ((sxx - syy).powi(2)
                + (syy - szz).powi(2)
                + (szz - sxx).powi(2)
                + 6.0 * (sxy * sxy + syz * syz + sxz * sxz)))
            .max(0.0)
            .sqrt();
        if vm.is_finite() && vm > max_vm {
            max_vm = vm;
        }
    }
    max_vm
}

/// Runs finite-strain 3D tetrahedral hyperelasticity via `fem::nonlinear::solve_tet3d_nonlinear_nedo`.
pub fn execute_real_fem_nonlinear(
    dims_m: [f64; 3],
    material: &MaterialSpec,
    tip_load_n: f64,
    model: HyperelasticModel,
) -> Result<NonlinearFemResult, String> {
    let (nx, ny, nz) = (4usize, 2usize, 2usize);
    let mesh = TetMesh::structured_box(dims_m[0], dims_m[1], dims_m[2], nx, ny, nz);
    let idx = |i: usize, j: usize, k: usize| (k * (ny + 1) + j) * (nx + 1) + i;

    let mut dirichlet_nodes = Vec::new();
    for k in 0..=nz {
        for j in 0..=ny {
            dirichlet_nodes.push((idx(0, j, k), FemVec3::ZERO));
        }
    }
    let tip_nodes = (ny + 1) * (nz + 1);
    let f_per = tip_load_n / (tip_nodes as f64);
    let mut nodal_forces = Vec::with_capacity(tip_nodes);
    for k in 0..=nz {
        for j in 0..=ny {
            nodal_forces.push((idx(nx, j, k), FemVec3::new(0.0, f_per, 0.0)));
        }
    }
    let cfg = NonlinearFemConfig::for_mesh(&mesh, model);
    solve_tet3d_nonlinear_nedo(
        &mesh,
        material.youngs_modulus_pa,
        material.poisson_ratio,
        &dirichlet_nodes,
        &nodal_forces,
        None,
        &cfg,
    )
    .map_err(|e| e.to_string())
}

pub struct FemDirectFactorProvider {
    contract: CapabilityContract,
}

impl FemDirectFactorProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "simulation.fem",
            "fem_direct_factor",
            &["solve_linear_and_reuse"],
            vec![],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("dof_count", "f64", "Total 3D tet mesh DOFs"),
                    OutputFieldSpec::new("tet_max_disp_m", "f64", "Max 3D displacement (m)"),
                    OutputFieldSpec::new(
                        "multi_loadcase_ratio",
                        "f64",
                        "Ratio of 2x RHS reuse solve over 1x RHS solve",
                    ),
                ],
                vec![OutputFieldSpec::new(
                    "factorizer",
                    "string",
                    "fem::solver::DirectFactor",
                )],
                false,
            ),
            &["reject_unknown_keys"],
        );
        Self { contract }
    }
}

impl Default for FemDirectFactorProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for FemDirectFactorProvider {
    fn capability_id(&self) -> &'static str {
        "simulation.fem"
    }

    fn backend_id(&self) -> &'static str {
        "fem_direct_factor"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, _params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let mesh = TetMesh::structured_box(0.5, 0.1, 0.1, 4, 2, 2);
        let n_dofs = mesh.nodes.len() * 3;
        let cfg = default_fem_config();
        let mut builder = CsrBuilder::new(n_dofs, cfg.max_dofs)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let idx = |i: usize, j: usize, k: usize| (k * 3 + j) * 5 + i;
        let mut dirichlet = Vec::new();
        let mut forces = Vec::new();
        for k in 0..=2 {
            for j in 0..=2 {
                let nid = idx(0, j, k);
                dirichlet.push((nid * 3, 0.0));
                dirichlet.push((nid * 3 + 1, 0.0));
                dirichlet.push((nid * 3 + 2, 0.0));
                forces.push((idx(4, j, k), FemVec3::new(0.0, -500.0, 0.0)));
            }
        }
        let mat = MaterialSpec::structural_steel();
        let u = solve_tet3d_elasticity(
            &mesh,
            mat.youngs_modulus_pa,
            mat.poisson_ratio,
            &dirichlet,
            &forces,
            &cfg,
        )
        .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let max_disp = u.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);

        let mut rhs1 = vec![1.0_f64; n_dofs];
        let mut rhs2 = vec![2.0_f64; n_dofs];
        for i in 0..n_dofs {
            builder.add_entry(i, i, 4.0);
            if i + 1 < n_dofs {
                builder.add_entry(i, i + 1, -1.0);
                builder.add_entry(i + 1, i, -1.0);
            }
        }
        builder
            .apply_dirichlet(&mut rhs1, &[(0, 0.0)])
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let mut builder2 = CsrBuilder::new(n_dofs, cfg.max_dofs)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        for i in 0..n_dofs {
            builder2.add_entry(i, i, 4.0);
            if i + 1 < n_dofs {
                builder2.add_entry(i, i + 1, -1.0);
                builder2.add_entry(i + 1, i, -1.0);
            }
        }
        builder2
            .apply_dirichlet(&mut rhs2, &[(0, 0.0)])
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let factor = builder
            .finish()
            .factorize_direct()
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let sol1 = factor
            .solve(&rhs1)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let sol2 = factor
            .solve(&rhs2)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics.insert("dof_count".into(), n_dofs as f64);
        out.metrics.insert("tet_max_disp_m".into(), max_disp);
        out.metrics.insert(
            "multi_loadcase_ratio".into(),
            sol2.last().copied().unwrap_or(0.0) / sol1.last().copied().unwrap_or(1.0).max(1e-12),
        );
        out.details
            .insert("factorizer".into(), "fem::solver::DirectFactor".into());
        Ok(out)
    }
}

pub struct FemNonlinearNedoProvider {
    contract: CapabilityContract,
}

impl FemNonlinearNedoProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "simulation.fem",
            "fem_nonlinear_nedo",
            &["solve_hyperelastic"],
            vec![ContractParameter::string_enum(
                "model",
                "Hyperelastic constitutive model",
                "stable_neohookean",
                &["stable_neohookean", "st_venant_kirchhoff"],
            )],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("min_tet_jacobian", "f64", "Minimum deformed tet Jacobian"),
                    OutputFieldSpec::new("max_disp_m", "f64", "Maximum displacement magnitude (m)"),
                    OutputFieldSpec::new("initial_energy", "f64", "Initial strain energy"),
                    OutputFieldSpec::new("final_energy", "f64", "Final strain energy"),
                    OutputFieldSpec::new("initial_grad_rms", "f64", "Initial residual gradient RMS"),
                    OutputFieldSpec::new("final_grad_rms", "f64", "Final residual gradient RMS"),
                    OutputFieldSpec::new("iterations", "f64", "Solver iterations executed"),
                ],
                vec![
                    OutputFieldSpec::new("model", "string", "HyperelasticModel variant"),
                    OutputFieldSpec::new(
                        "solver",
                        "string",
                        "fem::nonlinear::solve_tet3d_nonlinear_nedo",
                    ),
                ],
                false,
            ),
            &[
                "reject_unknown_keys",
                "reject_wrong_types",
                "opt_in_narrow_domain_pilot",
            ],
        );
        Self { contract }
    }
}

impl Default for FemNonlinearNedoProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for FemNonlinearNedoProvider {
    fn capability_id(&self) -> &'static str {
        "simulation.fem"
    }

    fn backend_id(&self) -> &'static str {
        "fem_nonlinear_nedo"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let model_name = params.req_str("model")?;
        let model = match model_name.to_ascii_lowercase().as_str() {
            "stable_neohookean" => HyperelasticModel::StableNeoHookean,
            "st_venant_kirchhoff" => HyperelasticModel::StVenantKirchhoff,
            other => {
                return Err(AgentError::ValidationFailed(format!(
                    "parameter 'model' has unsupported value '{other}'"
                )));
            }
        };
        let mut mat = MaterialSpec::structural_steel();
        mat.youngs_modulus_pa = 1.0e5;
        mat.poisson_ratio = 0.35;
        let nl = execute_real_fem_nonlinear([1.0, 0.25, 0.25], &mat, -18.0, model)
            .map_err(AgentError::ValidationFailed)?;
        let max_disp = nl
            .displacements
            .iter()
            .map(|v| v.abs())
            .fold(0.0_f64, f64::max);

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics
            .insert("min_tet_jacobian".into(), nl.min_tet_jacobian);
        out.metrics.insert("max_disp_m".into(), max_disp);
        out.metrics
            .insert("initial_energy".into(), f64::from(nl.report.initial_energy));
        out.metrics
            .insert("final_energy".into(), f64::from(nl.report.final_energy));
        out.metrics.insert(
            "initial_grad_rms".into(),
            f64::from(nl.report.initial_grad_rms),
        );
        out.metrics
            .insert("final_grad_rms".into(), f64::from(nl.report.final_grad_rms));
        out.metrics
            .insert("iterations".into(), nl.report.iterations as f64);
        out.details.insert("model".into(), format!("{model:?}"));
        out.details.insert(
            "solver".into(),
            "fem::nonlinear::solve_tet3d_nonlinear_nedo".into(),
        );
        Ok(out)
    }
}

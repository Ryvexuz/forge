//! `simulation.fem` providers (`fem_direct_factor`, `fem_nonlinear_nedo`) and FEM studio helpers.

use std::collections::BTreeMap;

use crate::studio_shell::SimStudioState;
use crate::studio_shell::interactive::BeamCase;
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
use foundation::json::{JsonValue as Json, to_json_canonical};
use live_link::{FemAnalysisPayload, LiveDocument, MaterialSpec};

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
    /// Maximum absolute vertical nodal displacement in the solid mesh.
    pub max_deflection_m: f64,
    pub tet_max_deflection_m: f64,
    pub max_von_mises_pa: f64,
    pub safety_factor: Option<f64>,
    /// Separate Euler-Bernoulli references. No 3D modal solve is performed.
    pub beam_model: Option<&'static str>,
    pub beam_tip_deflection_m: Option<f64>,
    pub beam_midspan_deflection_m: Option<f64>,
    pub natural_freq_hz: Option<f64>,
    pub tet_count: usize,
    pub dof_count: usize,
}

const SOLVER: &str = "3D TET PREVIEW";
const STUDIO_PART: &str = "sim_cantilever";

fn preset_spec(sim: &SimStudioState) -> ([f64; 3], MaterialSpec) {
    let mut mat = MaterialSpec::structural_steel();
    mat.youngs_modulus_pa = f64::from(sim.stiffness_gpa) * 1.0e9;
    if mat.youngs_modulus_pa != 200e9 {
        mat.name = "Studio modified steel".into();
    }
    ([f64::from(sim.length_m), 0.14, 0.10], mat)
}

pub fn execute_real_fem_solve(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
) -> Result<FemPipelineResult, String> {
    let (dims, material) = preset_spec(sim);
    publish_study(sim, doc, STUDIO_PART, dims, &material, true)
}

/// Analyze a rectangular part given its exact Y-up dimensions in metres.
/// An existing CAD part must match the requested geometry and material.
pub fn execute_real_fem_solve_with_spec(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
    part_id: &str,
    dims_fem_m: [f64; 3],
    material: &MaterialSpec,
) -> Result<FemPipelineResult, String> {
    publish_study(sim, doc, part_id, dims_fem_m, material, false)
}

struct Study {
    result: FemPipelineResult,
    profile_y: [f32; 16],
    force_n: [f64; 3],
    load_location: &'static str,
}

fn compute_study(
    sim: &SimStudioState,
    [l_m, h_m, b_m]: [f64; 3],
    material: &MaterialSpec,
) -> Result<Study, String> {
    if sim.preset_idx >= 3 {
        return Err("unknown FEM load case".into());
    }
    material.validate().map_err(|e| e.to_string())?;
    if !sim.load_kn.is_finite() || ![l_m, h_m, b_m].iter().all(|v| v.is_finite() && *v > 0.0) {
        return Err("FEM requires a finite load and positive finite dimensions".into());
    }
    let cfg = default_fem_config();
    let case = sim.load_case();
    let force_n = case.force_n(sim.load_kn);
    let e_pa = material.youngs_modulus_pa;
    let nu = material.poisson_ratio;
    let (nx, ny, nz) = (8, 2, 2);
    let mesh = TetMesh::structured_box(l_m, h_m, b_m, nx, ny, nz);
    let idx = |i: usize, j: usize, k: usize| (k * (ny + 1) + j) * (nx + 1) + i;
    let mut dirichlet = Vec::new();
    let mut loaded = Vec::new();
    let load_location = match case {
        BeamCase::SimplySupported => {
            for k in 0..=nz {
                let left = idx(0, 0, k) * 3;
                dirichlet.extend([(left, 0.0), (left + 1, 0.0), (left + 2, 0.0)]);
                dirichlet.push((idx(nx, 0, k) * 3 + 1, 0.0));
                loaded.push(idx(nx / 2, ny, k));
            }
            "top_midspan_line"
        }
        BeamCase::Cantilever | BeamCase::CombinedCantilever => {
            for k in 0..=nz {
                for j in 0..=ny {
                    let left = idx(0, j, k) * 3;
                    dirichlet.extend([(left, 0.0), (left + 1, 0.0), (left + 2, 0.0)]);
                    loaded.push(idx(nx, j, k));
                }
            }
            "tip_face"
        }
    };
    let [fx, fy, fz] = force_n.map(|v| v / loaded.len() as f64);
    let forces: Vec<_> = loaded
        .into_iter()
        .map(|n| (n, FemVec3::new(fx, fy, fz)))
        .collect();
    let u3d = solve_tet3d_elasticity(&mesh, e_pa, nu, &dirichlet, &forces, &cfg)
        .map_err(|e| format!("fem solve_tet3d_elasticity failed: {e}"))?;
    if !u3d.iter().all(|v| v.is_finite()) {
        return Err("non-finite FEM displacement".into());
    }
    let max_deflection_3d_m = u3d
        .as_chunks::<3>()
        .0
        .iter()
        .map(|u| u[1].abs())
        .fold(0.0_f64, f64::max);
    let max_von_mises_pa = compute_max_tet_von_mises(&mesh, &u3d, e_pa, nu)?;
    let safety_factor =
        (max_von_mises_pa > 0.0).then(|| material.yield_strength_pa / max_von_mises_pa);
    let inertia_z = b_m * h_m.powi(3) / 12.0;
    let mass_per_m = material.density_kg_m3 * b_m * h_m;
    const BEAM_ELEMENTS: usize = 16;
    let (beam_model, tip, midspan, hz) = match case {
        BeamCase::Cantilever => {
            let u = solve_cantilever_beam(l_m, e_pa, inertia_z, force_n[1], BEAM_ELEMENTS, &cfg)
                .map_err(|e| format!("cantilever static reference failed: {e}"))?;
            let omega =
                cantilever_fundamental_omega1(l_m, e_pa, inertia_z, mass_per_m, BEAM_ELEMENTS)
                    .map_err(|e| format!("cantilever modal reference failed: {e}"))?;
            (
                Some("cantilever_euler_bernoulli_fem"),
                Some(u[2 * BEAM_ELEMENTS].abs()),
                None,
                Some(omega / std::f64::consts::TAU),
            )
        }
        BeamCase::SimplySupported => {
            let ei = e_pa * inertia_z;
            let delta = force_n[1].abs() * l_m.powi(3) / (48.0 * ei);
            let hz = std::f64::consts::PI * (ei / mass_per_m).sqrt() / (2.0 * l_m.powi(2));
            (
                Some("simply_supported_analytical"),
                None,
                Some(delta),
                Some(hz),
            )
        }
        BeamCase::CombinedCantilever => (None, None, None, None),
    };

    let mut profile_y = [0.0_f32; 16];
    if max_deflection_3d_m > 0.0 {
        for (p_idx, slot) in profile_y.iter_mut().enumerate() {
            let x = p_idx as f64 * nx as f64 / 15.0;
            let i = x.floor() as usize;
            let y = |i| u3d[idx(i, ny / 2, nz / 2) * 3 + 1];
            let sample = y(i) + x.fract() * (y((i + 1).min(nx)) - y(i));
            *slot = (sample.abs() / max_deflection_3d_m) as f32;
        }
    }
    Ok(Study {
        result: FemPipelineResult {
            asset_uri: String::new(),
            max_deflection_m: max_deflection_3d_m,
            tet_max_deflection_m: max_deflection_3d_m,
            max_von_mises_pa,
            safety_factor,
            beam_model,
            beam_tip_deflection_m: tip,
            beam_midspan_deflection_m: midspan,
            natural_freq_hz: hz,
            tet_count: mesh.tets.len(),
            dof_count: mesh.nodes.len() * 3,
        },
        profile_y,
        force_n,
        load_location,
    })
}

impl Study {
    fn display(&self, sim: &mut SimStudioState) {
        let r = &self.result;
        sim.apply_real_fem_solution(
            (r.max_deflection_m * 1000.0) as f32,
            (r.max_von_mises_pa / 1e6) as f32,
            r.safety_factor,
            r.natural_freq_hz,
            self.profile_y,
            SOLVER,
        );
    }

    fn export(
        &self,
        sim: &SimStudioState,
        part_id: &str,
        dims: [f64; 3],
        mat: &MaterialSpec,
        geometry_revision: u64,
        part_revision: u64,
    ) -> Result<String, String> {
        let r = &self.result;
        let vector = |v: [f64; 3]| Json::Array(v.into_iter().map(Json::Float).collect());
        let mm = |meters: f64| Json::Float(meters * 1000.0);
        let fields = [
            ("part_id", Json::String(part_id.into())),
            ("part_revision", Json::Int(part_revision as i64)),
            ("geometry_revision", Json::Int(geometry_revision as i64)),
            ("preset", Json::String(sim.preset_name().into())),
            ("solver", Json::String(SOLVER.into())),
            ("mesh_convergence_verified", Json::Bool(false)),
            ("geometry", Json::String("rectangular_box".into())),
            ("up_axis", Json::String("Y".into())),
            ("dims_m", vector(dims)),
            ("tets", Json::Int(r.tet_count as i64)),
            ("dofs", Json::Int(r.dof_count as i64)),
            ("load_kn", Json::Float(f64::from(sim.load_kn))),
            ("force_n", vector(self.force_n)),
            ("deflection_axis", Json::String("Y".into())),
            (
                "frequency_model",
                r.beam_model.map_or(Json::Null, |v| Json::String(v.into())),
            ),
            ("load_location", Json::String(self.load_location.into())),
            ("material", Json::String(mat.name.clone())),
            ("youngs_modulus_pa", Json::Float(mat.youngs_modulus_pa)),
            ("yield_strength_pa", Json::Float(mat.yield_strength_pa)),
            ("E_gpa", Json::Float(mat.youngs_modulus_pa / 1e9)),
            ("nu", Json::Float(mat.poisson_ratio)),
            ("rho", Json::Float(mat.density_kg_m3)),
            ("density_kg_m3", Json::Float(mat.density_kg_m3)),
            ("yield_mpa", Json::Float(mat.yield_strength_pa / 1e6)),
            ("max_abs_y_m", Json::Float(r.max_deflection_m)),
            ("max_von_mises_pa", Json::Float(r.max_von_mises_pa)),
            ("deflection_mm", mm(r.max_deflection_m)),
            ("tet_max_deflection_mm", mm(r.tet_max_deflection_m)),
            ("stress_mpa", Json::Float(r.max_von_mises_pa / 1e6)),
            ("sf", r.safety_factor.map_or(Json::Null, Json::Float)),
            (
                "beam_model",
                r.beam_model.map_or(Json::Null, |v| Json::String(v.into())),
            ),
            (
                "beam_tip_deflection_mm",
                r.beam_tip_deflection_m.map_or(Json::Null, mm),
            ),
            (
                "beam_midspan_deflection_mm",
                r.beam_midspan_deflection_m.map_or(Json::Null, mm),
            ),
            (
                "natural_freq_hz",
                r.natural_freq_hz.map_or(Json::Null, Json::Float),
            ),
        ];
        let object = Json::Object(fields.into_iter().map(|(k, v)| (k.into(), v)).collect());
        to_json_canonical(&object).map_err(|e| e.to_string())
    }
}

/// Initialize the interactive panel with the same solid model as subsequent edits.
/// Merely opening the panel must not publish a part.
pub(crate) fn preview_solid(sim: &mut SimStudioState) -> Result<(), String> {
    let (dims, material) = preset_spec(sim);
    compute_study(sim, dims, &material)?.display(sim);
    Ok(())
}

fn publish_study(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
    part_id: &str,
    dims: [f64; 3],
    material: &MaterialSpec,
    preset: bool,
) -> Result<FemPipelineResult, String> {
    if part_id.trim().is_empty() {
        return Err("FEM part ID must not be empty".into());
    }
    let part = doc.get_part(part_id);
    if let Some(existing) = part {
        if existing.simulation_owned != preset {
            return Err("CAD and simulation part IDs cannot overlap".into());
        }
        if !preset && (existing.dimensions_m != dims || &existing.phys.material != material) {
            return Err("FEM geometry or material does not match the current CAD revision".into());
        }
    }
    // Prepare and validate the complete payload before changing the document.
    // Editing only the load reuses the existing geometry/material revision.
    let (publish_box, geometry_revision, revision) = match part {
        Some(p) if p.dimensions_m == dims && &p.phys.material == material => {
            (false, p.geometry_revision, p.revision + 1)
        }
        Some(p) => (true, p.revision + 1, p.revision + 2),
        None => (true, 1, 2),
    };
    let mut study = compute_study(sim, dims, material)?;
    let r = &study.result;
    let fem = FemAnalysisPayload {
        max_von_mises_pa: r.max_von_mises_pa,
        safety_factor: r.safety_factor,
        max_displacement_m: r.max_deflection_m,
        natural_freq_hz: r.natural_freq_hz,
    };
    fem.validate().map_err(|e| e.to_string())?;
    let payload = study.export(sim, part_id, dims, material, geometry_revision, revision)?;
    let uri = if preset {
        "sim://fem/beam_solution.json".to_string()
    } else if part_id == "beam" {
        // The legacy preset already owns beam_solution.json.
        "sim://fem/parts/beam_solution.json".to_string()
    } else {
        format!("sim://fem/{part_id}_solution.json")
    };
    if doc
        .db
        .get_by_uri(&uri)
        .is_some_and(|a| a.metadata.get("part_id").is_none_or(|id| id != part_id))
    {
        return Err("FEM export URI already belongs to another asset".into());
    }
    if let Some(p) = part {
        for path in [&uri, &format!("live://fem/{part_id}")] {
            if let Some(asset) = doc.db.get_by_uri(path)
                && doc.db.transitive_dependents(asset.id).contains(&p.asset_id)
            {
                return Err("cyclic FEM dependency".into());
            }
        }
    }
    if publish_box {
        if preset {
            doc.publish_simulation_box(part_id, dims, material.clone(), 8, 12)
                .map_err(|e| e.to_string())?;
        } else {
            doc.publish_cad_part(part_id, dims, material.clone(), 8, 12)
                .map_err(|e| e.to_string())?;
        }
    }
    let attached = doc
        .attach_fem_study(
            part_id,
            fem,
            sim.preset_name(),
            r.beam_model.unwrap_or("none"),
        )
        .map_err(|e| e.to_string())?;
    let mut meta = BTreeMap::new();
    meta.insert("format".into(), "fem_json".into());
    meta.insert("part_id".into(), part_id.to_string());
    meta.insert("part_revision".into(), attached.revision.to_string());
    meta.insert(
        "geometry_revision".into(),
        attached.geometry_revision.to_string(),
    );
    meta.insert("engine".into(), "fem::solve_tet3d_elasticity".into());
    meta.insert("preset".into(), sim.preset_name().to_string());
    meta.insert("solver".into(), SOLVER.into());
    let id = doc
        .db
        .upsert(&uri, AssetKind::Generic, payload.into_bytes(), meta);
    doc.db
        .add_dependency(id, attached.asset_id)
        .map_err(|e| e.to_string())?;
    sim.length_m = dims[0] as f32;
    sim.stiffness_gpa = (material.youngs_modulus_pa / 1e9) as f32;
    study.display(sim);
    study.result.asset_uri = uri;
    Ok(study.result)
}

fn compute_max_tet_von_mises(
    mesh: &TetMesh,
    u: &[f64],
    youngs: f64,
    poisson: f64,
) -> Result<f64, String> {
    let lam = youngs * poisson / ((1.0 + poisson) * (1.0 - 2.0 * poisson));
    let mu = youngs / (2.0 * (1.0 + poisson));
    let mut max_vm = 0.0_f64;

    for &tet in &mesh.tets {
        let p0 = mesh.nodes[tet[0]];
        let e1 = mesh.nodes[tet[1]] - p0;
        let e2 = mesh.nodes[tet[2]] - p0;
        let e3 = mesh.nodes[tet[3]] - p0;
        let det6 = e1.dot(e2.cross(e3));
        if !det6.is_finite() || det6 <= 1e-18 {
            return Err("invalid stress recovery tetrahedron".into());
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
            .sqrt();
        if !vm.is_finite() {
            return Err("non-finite von Mises stress".into());
        }
        max_vm = max_vm.max(vm);
    }
    Ok(max_vm)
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
                    OutputFieldSpec::new(
                        "min_tet_jacobian",
                        "f64",
                        "Minimum deformed tet Jacobian",
                    ),
                    OutputFieldSpec::new("max_disp_m", "f64", "Maximum displacement magnitude (m)"),
                    OutputFieldSpec::new("initial_energy", "f64", "Initial strain energy"),
                    OutputFieldSpec::new("final_energy", "f64", "Final strain energy"),
                    OutputFieldSpec::new(
                        "initial_grad_rms",
                        "f64",
                        "Initial residual gradient RMS",
                    ),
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

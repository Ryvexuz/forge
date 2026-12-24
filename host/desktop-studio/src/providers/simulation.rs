//! `simulation.fem` providers (`fem_direct_factor`, `fem_nonlinear_nedo`) and FEM studio helpers.

use std::collections::BTreeMap;

use crate::studio_shell::SimStudioState;
use crate::studio_shell::interactive::{BeamCase, FemSurface, FemSurfaceNode};
use agent_api::{
    AgentError, CapabilityContract, CapabilityOutcome, CapabilityProvider, ContractParameter,
    OutputFieldSpec, OutputShapeSpec, ProviderRegistry, ValidatedParams,
};
use asset_db::AssetKind;
use fem::{
    CsrBuilder, FemConfig, HyperelasticModel, NonlinearFemConfig, NonlinearFemResult, Tet10Mesh,
    TetMesh, Vec3 as FemVec3, cantilever_fundamental_omega1, solve_cantilever_beam,
    solve_tet3d_elasticity, solve_tet3d_nonlinear_nedo,
};
use foundation::json::{JsonValue as Json, parse_json, to_json_canonical};
use live_link::{
    FemAnalysisPayload, LiveDocument, MaterialSpec, PartGeometry, PhysicalAssetRecord,
};
use std::sync::Arc;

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
    /// Magnitude of the mean vertical displacement over the loaded face or line.
    pub loaded_mean_deflection_m: f64,
    pub max_von_mises_pa: f64,
    pub rms_von_mises_pa: f64,
    pub peak_position_m: Option<[f64; 3]>,
    pub refinement: Option<MeshComparison>,
    /// True only when a doubled mesh agreed with this one; see [`MeshComparison::converged`].
    pub mesh_convergence_verified: bool,
    pub equilibrium: FemEquilibrium,
    /// Preview only. Yield divided by the recovered peak, with no convergence or certification claim.
    pub safety_factor: Option<f64>,
    /// Separate Euler-Bernoulli references. No 3D modal solve is performed.
    pub beam_model: Option<&'static str>,
    pub beam_tip_deflection_m: Option<f64>,
    pub beam_midspan_deflection_m: Option<f64>,
    pub natural_freq_hz: Option<f64>,
    pub tet_count: usize,
    pub dof_count: usize,
}

/// A refinement observation, without extrapolating a limiting stress.
#[derive(Debug, Clone)]
pub struct MeshComparison {
    pub cells: [usize; 3],
    pub peak_pa: f64,
    pub rms_pa: f64,
    pub max_y_m: f64,
    pub loaded_mean_deflection_m: f64,
    pub max_y_change_pct: Option<f64>,
    pub loaded_mean_change_pct: Option<f64>,
    pub equilibrium: FemEquilibrium,
    pub peak_position_m: Option<[f64; 3]>,
    pub peak_change_pct: Option<f64>,
    pub rms_change_pct: Option<f64>,
    /// Both meshes put the stress peak on the same node. A peak that moves
    /// with the mesh marks a stress singularity, which never converges.
    pub peak_location_stable: bool,
    /// Every stress and displacement change is defined and within
    /// [`MESH_CONVERGENCE_TOL_PCT`], and the peak location is stable.
    pub converged: bool,
}

/// Largest relative change, in percent, between the base and doubled meshes
/// for the peak and RMS stress and the maximum and loaded-mean deflection.
pub const MESH_CONVERGENCE_TOL_PCT: f64 = 1.0;

impl MeshComparison {
    fn between(base: &FemPipelineResult, fine: &FemPipelineResult, dims_m: [f64; 3]) -> Self {
        let percent = |a: f64, b: f64| (a > 0.0).then(|| 100.0 * (b / a - 1.0));
        // Every base node is also a refined node, so a stable peak lies within
        // half a refined cell on each axis.
        let peak_location_stable = match (base.peak_position_m, fine.peak_position_m) {
            (Some(a), Some(b)) => {
                (0..3).all(|i| (a[i] - b[i]).abs() <= 0.25 * dims_m[i] / REFINED_CELLS[i] as f64)
            }
            _ => false,
        };
        let mut check = Self {
            cells: REFINED_CELLS,
            peak_pa: fine.max_von_mises_pa,
            rms_pa: fine.rms_von_mises_pa,
            max_y_m: fine.tet_max_deflection_m,
            loaded_mean_deflection_m: fine.loaded_mean_deflection_m,
            max_y_change_pct: percent(base.tet_max_deflection_m, fine.tet_max_deflection_m),
            loaded_mean_change_pct: percent(
                base.loaded_mean_deflection_m,
                fine.loaded_mean_deflection_m,
            ),
            equilibrium: fine.equilibrium,
            peak_position_m: fine.peak_position_m,
            peak_change_pct: percent(base.max_von_mises_pa, fine.max_von_mises_pa),
            rms_change_pct: percent(base.rms_von_mises_pa, fine.rms_von_mises_pa),
            peak_location_stable,
            converged: false,
        };
        check.converged = check.peak_location_stable
            && [
                check.peak_change_pct,
                check.rms_change_pct,
                check.max_y_change_pct,
                check.loaded_mean_change_pct,
            ]
            .iter()
            .all(|d| d.is_some_and(|d| d.abs() <= MESH_CONVERGENCE_TOL_PCT));
        check
    }

    /// The value recorded as `mesh_convergence_status` in the FEM export.
    pub(crate) fn status(check: Option<&Self>) -> &'static str {
        match check {
            None => "unchecked",
            Some(c) if c.converged => "converged",
            Some(_) => "unconverged",
        }
    }
}

/// SI resultants of the assembled nodal loads and support reactions.
/// Moments use the lower corner of the Y-up solver box, not the body center.
#[derive(Debug, Clone, Copy)]
pub struct FemEquilibrium {
    pub applied_force_n: FemVec3,
    pub applied_moment_about_origin_nm: FemVec3,
    pub left_reaction_n: FemVec3,
    pub right_reaction_n: FemVec3,
    pub reaction_moment_about_origin_nm: FemVec3,
}

impl FemEquilibrium {
    pub fn force_residual_n(&self) -> FemVec3 {
        self.applied_force_n + self.left_reaction_n + self.right_reaction_n
    }

    pub fn moment_residual_nm(&self) -> FemVec3 {
        self.applied_moment_about_origin_nm + self.reaction_moment_about_origin_nm
    }

    fn check(&self, requested: FemVec3, center: FemVec3, span: f64) -> Result<(), String> {
        // Test both the requested load and equilibrium. A misplaced or omitted
        // traction could balance its own reactions while solving the wrong case.
        let force_tol = 1e-7 * requested.length_hypot();
        let moment_tol = force_tol * span;
        let within = |v: FemVec3, tol: f64| tol.is_finite() && v.length_hypot() <= tol;
        if !within(self.applied_force_n - requested, force_tol)
            || !within(
                self.applied_moment_about_origin_nm - center.cross(requested),
                moment_tol,
            )
        {
            return Err("FEM applied force or moment disagrees with requested load".into());
        }
        if !within(self.force_residual_n(), force_tol)
            || !within(self.moment_residual_nm(), moment_tol)
        {
            return Err("FEM reactions violate force or moment equilibrium".into());
        }
        Ok(())
    }

    fn export(&self, fields: &mut BTreeMap<String, Json>) {
        for (name, value) in [
            ("applied_force_n", self.applied_force_n),
            (
                "applied_moment_about_origin_nm",
                self.applied_moment_about_origin_nm,
            ),
            ("left_reaction_n", self.left_reaction_n),
            ("right_reaction_n", self.right_reaction_n),
            (
                "reaction_moment_about_origin_nm",
                self.reaction_moment_about_origin_nm,
            ),
            ("force_residual_n", self.force_residual_n()),
            ("moment_residual_nm", self.moment_residual_nm()),
        ] {
            fields.insert(
                name.into(),
                Json::Array(value.to_array().map(Json::Float).to_vec()),
            );
        }
    }
}

#[cfg(test)]
#[test]
fn equilibrium_rejects_a_balanced_wrong_load_and_independent_reaction_faults() {
    // Start with the exact resultants for a centered load on a pin and roller.
    let force = FemVec3::new(0., -1000., 0.);
    let center = FemVec3::new(1., 0.14, 0.05);
    let balance = FemEquilibrium {
        applied_force_n: force,
        applied_moment_about_origin_nm: FemVec3::new(50., 0., -1000.),
        left_reaction_n: FemVec3::Y * 500.,
        right_reaction_n: FemVec3::Y * 500.,
        reaction_moment_about_origin_nm: FemVec3::new(-50., 0., 1000.),
    };
    let check = |e: FemEquilibrium| e.check(force, center, 2.);
    check(balance).unwrap();
    let mut fault = balance;
    fault.right_reaction_n += FemVec3::X;
    assert!(check(fault).is_err());
    fault = balance;
    fault.reaction_moment_about_origin_nm += FemVec3::Z;
    assert!(check(fault).is_err());
    fault.applied_moment_about_origin_nm -= FemVec3::Z;
    assert!(check(fault).unwrap_err().contains("requested"));
    fault = balance;
    fault.applied_force_n += FemVec3::X;
    fault.left_reaction_n -= FemVec3::X;
    assert!(check(fault).unwrap_err().contains("requested"));
}

const SOLVER: &str = "TET10 PREVIEW";
// Even subdivisions keep the centreline and midspan load on mesh edges.
const SOLID_CELLS: [usize; 3] = [16, 2, 2];
const REFINED_CELLS: [usize; 3] = [32, 4, 4];

enum StudyTarget {
    Cad,
    CheckCadMesh,
    Preset,
    CheckMesh,
}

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
    publish_study(sim, doc, STUDIO_PART, dims, &material, StudyTarget::Preset)
}

/// Check a doubled resolution without changing the base result or material.
pub fn check_fem_mesh(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
) -> Result<FemPipelineResult, String> {
    let (dims, material) = preset_spec(sim);
    publish_study(
        sim,
        doc,
        STUDIO_PART,
        dims,
        &material,
        StudyTarget::CheckMesh,
    )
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
    publish_study(sim, doc, part_id, dims_fem_m, material, StudyTarget::Cad)
}

/// Compare two meshes against an exact current CAD box revision.
/// A superseded load case is stale even when its material and dimensions match.
pub fn check_cad_fem_mesh(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
    expected: &PhysicalAssetRecord,
) -> Result<FemPipelineResult, String> {
    let part = doc
        .verified_part(&expected.part_id)
        .map_err(|e| e.to_string())?;
    if part != expected {
        return Err("stale CAD study input".into());
    }
    publish_study(
        sim,
        doc,
        &expected.part_id,
        expected.dimensions_m,
        &expected.phys.material,
        StudyTarget::CheckCadMesh,
    )
}

/// The combined export already owns the candidate and commits it after file I/O.
pub(crate) fn solve_cad_candidate(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
    part_id: &str,
    dims: [f64; 3],
    material: &MaterialSpec,
) -> Result<FemPipelineResult, String> {
    publish_candidate(sim, doc, part_id, dims, material, StudyTarget::Cad)
}

struct Study {
    surface: Option<Arc<FemSurface>>,
    result: FemPipelineResult,
    profile_y: [f32; 16],
    stress_profile_pa: [f64; 16],
    constrained_dofs: usize,
    force_n: [f64; 3],
    load_location: &'static str,
}

// On a conforming mesh each interior face occurs twice. Split the remaining
// faces at the actual quadratic edge nodes so deformation includes their DOFs.
fn display_surface(
    mesh: &TetMesh,
    solid: &Tet10Mesh,
    solution: &fem::Tet10Solution,
    dims_m: [f64; 3],
    peak_position_m: Option<[f64; 3]>,
    reaction_y_n: [f64; 2],
    load_location: &'static str,
) -> Result<FemSurface, String> {
    let mut boundary = std::collections::BTreeSet::new();
    for &[a, b, c, d] in &mesh.tets {
        for mut face in [[a, b, c], [a, b, d], [a, c, d], [b, c, d]] {
            face.sort_unstable();
            if !boundary.insert(face) {
                boundary.remove(&face);
            }
        }
    }
    let mut nodes = Vec::new();
    let mut indices = vec![None; solid.nodes().len()];
    let mut node = |id: usize, stress_pa: f64| {
        *indices[id].get_or_insert_with(|| {
            nodes.push(FemSurfaceNode {
                position_m: solid.nodes()[id].to_array(),
                displacement_m: std::array::from_fn(|j| solution.displacements[3 * id + j]),
                stress_pa,
            });
            nodes.len() - 1
        })
    };
    let peaks = &solution.vertex_peaks_pa;
    let mut triangles = Vec::with_capacity(4 * boundary.len());
    for [a, b, c] in boundary {
        let [i, j, k] = [a, b, c].map(|id| node(id, peaks[id]));
        // Colour is interpolated from the exported corner peaks. This is
        // separate from the displacement, which is solved at every node.
        let mut mid = |a: usize, b: usize| {
            let id = solid.midpoint(a, b).ok_or("missing surface midpoint")?;
            Ok::<_, String>(node(id, 0.5 * (peaks[a] + peaks[b])))
        };
        let (ij, jk, ki) = (mid(a, b)?, mid(b, c)?, mid(c, a)?);
        triangles.extend([[i, ij, ki], [ij, j, jk], [ki, jk, k], [ij, jk, ki]]);
    }
    Ok(FemSurface {
        dims_m,
        nodes,
        triangles,
        peak_pa: solution.max_von_mises_pa,
        peak_position_m,
        rms_pa: solution.rms_von_mises_pa,
        reaction_y_n,
        load_location,
        tet_count: mesh.tets.len(),
        dof_count: solution.displacements.len(),
    })
}

fn compute_study(
    sim: &SimStudioState,
    [l_m, h_m, b_m]: [f64; 3],
    material: &MaterialSpec,
    cells: [usize; 3],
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
    let [nx, ny, nz] = cells;
    let mesh = TetMesh::structured_box(l_m, h_m, b_m, nx, ny, nz);
    let solid = Tet10Mesh::from_linear(&mesh, &cfg).map_err(|e| e.to_string())?;
    let idx = |i: usize, j: usize, k: usize| (k * (ny + 1) + j) * (nx + 1) + i;
    let mut dirichlet = Vec::new();
    for (id, v) in solid.nodes().iter().enumerate() {
        if case == BeamCase::SimplySupported {
            if v.y == 0.0 && (v.x == 0.0 || v.x == l_m) {
                dirichlet.push((3 * id + 1, 0.0));
            }
        } else if v.x == 0.0 {
            dirichlet.extend((0..3).map(|i| (3 * id + i, 0.0)));
        }
    }
    if case == BeamCase::SimplySupported {
        // Two vertical support lines. Remove the three remaining in-plane
        // rigid modes at their centres, leaving axial travel at the roller
        // and transverse contraction across the width free.
        let pin = idx(0, 0, nz / 2);
        let roller = idx(nx, 0, nz / 2);
        dirichlet.extend([(3 * pin, 0.0), (3 * pin + 2, 0.0), (3 * roller + 2, 0.0)]);
    }
    let total = FemVec3::from_array(force_n);
    let (load_location, forces) = match case {
        BeamCase::SimplySupported if sim.supported_strip => {
            // Both grids have cell boundaries exactly at 3/8 and 5/8 span.
            let strip = (0.375 * l_m)..=(0.625 * l_m);
            let traction = total / (0.25 * l_m * b_m);
            let forces = solid
                .face_load(|v| (v.y == h_m && strip.contains(&v.x)).then_some(traction))
                .map_err(|e| e.to_string())?;
            ("top_midspan_strip", forces)
        }
        BeamCase::SimplySupported => {
            // Integrating the quadratic line basis gives weights 1:4:1.
            let unit = total / (6 * nz) as f64;
            let mut forces = Vec::with_capacity(3 * nz);
            for k in 0..nz {
                let a = idx(nx / 2, ny, k);
                let b = idx(nx / 2, ny, k + 1);
                let mid = solid.midpoint(a, b).ok_or("missing midspan load edge")?;
                forces.extend([(a, unit), (mid, unit * 4.0), (b, unit)]);
            }
            ("top_midspan_line", forces)
        }
        BeamCase::Cantilever | BeamCase::CombinedCantilever => {
            let traction = total / (h_m * b_m);
            let forces = solid
                .face_load(|v| (v.x == l_m).then_some(traction))
                .map_err(|e| e.to_string())?;
            ("tip_face", forces)
        }
    };
    let solution = solid
        .solve(e_pa, nu, &dirichlet, &forces, &cfg)
        .map_err(|e| format!("FEM Tet10 solve failed: {e}"))?;
    if solution.reactions_n.len() != dirichlet.len() {
        return Err("incomplete FEM reactions".into());
    }
    let mut reactions_n = [FemVec3::ZERO; 2];
    let mut reaction_moment_nm = FemVec3::ZERO;
    for (&(dof, _), &force) in dirichlet.iter().zip(&solution.reactions_n) {
        let pos = solid.nodes()[dof / 3];
        let direction = [FemVec3::X, FemVec3::Y, FemVec3::Z][dof % 3];
        let reaction = direction * force;
        reactions_n[usize::from(pos.x == l_m)] += reaction;
        reaction_moment_nm += pos.cross(reaction);
    }
    let mut equilibrium = FemEquilibrium {
        applied_force_n: FemVec3::ZERO,
        applied_moment_about_origin_nm: FemVec3::ZERO,
        left_reaction_n: reactions_n[0],
        right_reaction_n: reactions_n[1],
        reaction_moment_about_origin_nm: reaction_moment_nm,
    };
    for &(node, force) in &forces {
        equilibrium.applied_force_n += force;
        equilibrium.applied_moment_about_origin_nm += solid.nodes()[node].cross(force);
    }
    let center = if case == BeamCase::SimplySupported {
        FemVec3::new(l_m * 0.5, h_m, b_m * 0.5)
    } else {
        FemVec3::new(l_m, h_m * 0.5, b_m * 0.5)
    };
    equilibrium.check(total, center, l_m.max(h_m).max(b_m))?;
    let mut stress_profile_pa = [0.0_f64; 16];
    let mut peak_position_m = None;
    let mut peak = 0.0;
    for (i, &stress) in solution.vertex_peaks_pa.iter().enumerate() {
        let station = ((i % (nx + 1)) * 15 + nx / 2) / nx;
        stress_profile_pa[station] = stress_profile_pa[station].max(stress);
        if stress > peak {
            peak = stress;
            peak_position_m = Some(mesh.nodes[i].to_array());
        }
    }
    let surface = if cells == SOLID_CELLS {
        Some(Arc::new(display_surface(
            &mesh,
            &solid,
            &solution,
            [l_m, h_m, b_m],
            peak_position_m,
            reactions_n.map(|v| v.y),
            load_location,
        )?))
    } else {
        None
    };
    let u3d = solution.displacements;
    // The consistent forces integrate the shape functions against a uniform
    // traction. Their normalized weights integrate the loaded displacement.
    let loaded_mean_deflection_m = if force_n[1] == 0.0 {
        0.0
    } else {
        forces
            .iter()
            .map(|(i, f)| u3d[3 * i + 1] * (f.y / force_n[1]))
            .sum::<f64>()
            .abs()
    };
    let max_deflection_3d_m = u3d
        .as_chunks::<3>()
        .0
        .iter()
        .map(|u| u[1].abs())
        .fold(0.0_f64, f64::max);
    let max_von_mises_pa = solution.max_von_mises_pa;
    // A direct call can supply a finite load outside the authored panel's
    // range. Reject an unrepresentable preview before publishing any assets.
    if cells == SOLID_CELLS
        && (!((max_deflection_3d_m * 1000.0) as f32).is_finite()
            || !((max_von_mises_pa / 1e6) as f32).is_finite())
    {
        return Err("FEM solution overflows the displayed mm or MPa value".into());
    }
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
            let delta = sim.supported_beam_coefficients().0 * force_n[1].abs() * l_m.powi(3) / ei;
            let hz = std::f64::consts::PI * (ei / mass_per_m).sqrt() / (2.0 * l_m.powi(2));
            (
                Some(if sim.supported_strip {
                    "supported_uniform_strip_analytical"
                } else {
                    "simply_supported_analytical"
                }),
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
            let i = (x.floor() as usize).min(nx - 1);
            let t = x - i as f64;
            let a = idx(i, ny / 2, nz / 2);
            let b = idx(i + 1, ny / 2, nz / 2);
            let m = solid.midpoint(a, b).ok_or("missing centreline edge")?;
            let y = |id: usize| u3d[id * 3 + 1];
            let sample = (1.0 - t) * (1.0 - 2.0 * t) * y(a)
                + 4.0 * t * (1.0 - t) * y(m)
                + t * (2.0 * t - 1.0) * y(b);
            *slot = (sample.abs() / max_deflection_3d_m) as f32;
        }
    }
    Ok(Study {
        surface,
        result: FemPipelineResult {
            asset_uri: String::new(),
            max_deflection_m: max_deflection_3d_m,
            tet_max_deflection_m: max_deflection_3d_m,
            loaded_mean_deflection_m,
            max_von_mises_pa,
            rms_von_mises_pa: solution.rms_von_mises_pa,
            peak_position_m,
            refinement: None,
            mesh_convergence_verified: false,
            equilibrium,
            safety_factor,
            beam_model,
            beam_tip_deflection_m: tip,
            beam_midspan_deflection_m: midspan,
            natural_freq_hz: hz,
            tet_count: mesh.tets.len(),
            dof_count: u3d.len(),
        },
        profile_y,
        constrained_dofs: dirichlet.len(),
        stress_profile_pa,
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
        sim.surface = self.surface.clone();
        sim.relative_stress = Some(self.stress_profile_pa.map(|s| {
            if r.max_von_mises_pa == 0.0 {
                0.0
            } else {
                (s / r.max_von_mises_pa) as f32
            }
        }));
    }

    fn export(&self, sim: &SimStudioState, part: &PhysicalAssetRecord) -> Result<String, String> {
        let dims = part.dimensions_m;
        let mat = &part.phys.material;
        let source = &part.source;
        let r = &self.result;
        let vector = |v: [f64; 3]| Json::Array(v.into_iter().map(Json::Float).collect());
        let mm = |meters: f64| Json::Float(meters * 1000.0);
        let cells = |v: [usize; 3]| Json::Array(v.map(|n| Json::Int(n as i64)).to_vec());
        let refinement = r.refinement.as_ref().map_or(Json::Null, |check| {
            let mut fields = BTreeMap::from([
                ("mesh_cells".into(), cells(check.cells)),
                ("max_von_mises_pa".into(), Json::Float(check.peak_pa)),
                ("rms_von_mises_pa".into(), Json::Float(check.rms_pa)),
                ("max_abs_y_m".into(), Json::Float(check.max_y_m)),
                (
                    "loaded_mean_deflection_m".into(),
                    Json::Float(check.loaded_mean_deflection_m),
                ),
                (
                    "max_y_change_pct".into(),
                    check.max_y_change_pct.map_or(Json::Null, Json::Float),
                ),
                (
                    "loaded_mean_change_pct".into(),
                    check.loaded_mean_change_pct.map_or(Json::Null, Json::Float),
                ),
                (
                    "peak_position_m".into(),
                    check.peak_position_m.map_or(Json::Null, vector),
                ),
                (
                    "peak_change_pct".into(),
                    check.peak_change_pct.map_or(Json::Null, Json::Float),
                ),
                (
                    "rms_change_pct".into(),
                    check.rms_change_pct.map_or(Json::Null, Json::Float),
                ),
                (
                    "peak_location_stable".into(),
                    Json::Bool(check.peak_location_stable),
                ),
                ("converged".into(), Json::Bool(check.converged)),
            ]);
            check.equilibrium.export(&mut fields);
            Json::Object(fields)
        });
        let converged = r
            .refinement
            .as_ref()
            .filter(|c| c.converged && r.mesh_convergence_verified);
        let support = if sim.load_case() == BeamCase::SimplySupported {
            "pin_roller"
        } else {
            "clamped_face"
        };
        let fields = [
            ("part_id", Json::String(part.part_id.clone())),
            ("part_revision", Json::Int(part.revision as i64)),
            (
                "geometry_revision",
                Json::Int(part.geometry_revision as i64),
            ),
            ("source_asset", Json::Int(source.id.0 as i64)),
            ("source_version", Json::Int(source.version as i64)),
            ("source_sha256", Json::String(source.payload_sha256.clone())),
            (
                "source_manifest_sha256",
                Json::String(source.manifest_sha256.clone()),
            ),
            (
                "step_sha256",
                source
                    .metadata
                    .get("step_sha256")
                    .cloned()
                    .map_or(Json::Null, Json::String),
            ),
            (
                "source_unit",
                Json::String(part.source_frame.unit.as_str().into()),
            ),
            (
                "source_up_axis",
                Json::String(part.source_frame.up_axis.as_str().into()),
            ),
            (
                "source_origin",
                Json::String(format!("{:?}", part.source_frame.origin)),
            ),
            ("unit", Json::String("m".into())),
            ("origin", Json::String("CornerMin".into())),
            ("friction_coeff", Json::Float(mat.friction_coeff)),
            ("restitution_coeff", Json::Float(mat.restitution_coeff)),
            ("preset", Json::String(sim.preset_name().into())),
            ("solver", Json::String(SOLVER.into())),
            ("element", Json::String("TET10".into())),
            ("mesh_cells", cells(SOLID_CELLS)),
            ("refinement", refinement),
            ("support_model", Json::String(support.into())),
            ("constrained_dofs", Json::Int(self.constrained_dofs as i64)),
            (
                "peak_position_m",
                r.peak_position_m.map_or(Json::Null, vector),
            ),
            ("rms_von_mises_pa", Json::Float(r.rms_von_mises_pa)),
            (
                "stress_profile_pa",
                Json::Array(self.stress_profile_pa.map(Json::Float).to_vec()),
            ),
            (
                "strip_width_m",
                if self.load_location == "top_midspan_strip" {
                    Json::Float(dims[0] / 4.)
                } else {
                    Json::Null
                },
            ),
            (
                "stress_recovery",
                Json::String("element_vertex_peak".into()),
            ),
            (
                "mesh_convergence_verified",
                Json::Bool(r.mesh_convergence_verified),
            ),
            (
                "mesh_convergence_status",
                Json::String(MeshComparison::status(r.refinement.as_ref()).into()),
            ),
            (
                "mesh_convergence_tol_pct",
                Json::Float(MESH_CONVERGENCE_TOL_PCT),
            ),
            // Released only after a passing refinement check, from the finer mesh.
            (
                "converged_max_von_mises_pa",
                converged.map_or(Json::Null, |c| Json::Float(c.peak_pa)),
            ),
            (
                "converged_sf",
                converged
                    .filter(|c| c.peak_pa > 0.0)
                    .map_or(Json::Null, |c| {
                        Json::Float(mat.yield_strength_pa / c.peak_pa)
                    }),
            ),
            ("stress_verified", Json::Bool(false)),
            ("safety_factor_verified", Json::Bool(false)),
            (
                "safety_factor_basis",
                Json::String("yield_over_preview_peak".into()),
            ),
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
            (
                "loaded_mean_deflection_m",
                Json::Float(r.loaded_mean_deflection_m),
            ),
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
        let mut object = fields.into_iter().map(|(k, v)| (k.into(), v)).collect();
        r.equilibrium.export(&mut object);
        to_json_canonical(&Json::Object(object)).map_err(|e| e.to_string())
    }
}

/// Initialize the interactive panel with the same solid model as subsequent edits.
/// Merely opening the panel must not publish a part.
pub(crate) fn preview_solid(sim: &mut SimStudioState) -> Result<(), String> {
    let (dims, material) = preset_spec(sim);
    compute_study(sim, dims, &material, SOLID_CELLS)?.display(sim);
    Ok(())
}

fn publish_study(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
    part_id: &str,
    dims: [f64; 3],
    material: &MaterialSpec,
    target: StudyTarget,
) -> Result<FemPipelineResult, String> {
    // Only explicit publication takes a snapshot. Per-frame preview has no database writes.
    doc.stage_update(|candidate| publish_candidate(sim, candidate, part_id, dims, material, target))
}

fn publish_candidate(
    sim: &mut SimStudioState,
    doc: &mut LiveDocument,
    part_id: &str,
    dims: [f64; 3],
    material: &MaterialSpec,
    target: StudyTarget,
) -> Result<FemPipelineResult, String> {
    let preset = !matches!(target, StudyTarget::Cad | StudyTarget::CheckCadMesh);
    if part_id.trim().is_empty() {
        return Err("FEM part ID must not be empty".into());
    }
    let part = doc.get_part(part_id);
    if let Some(existing) = part {
        doc.verified_part(part_id).map_err(|e| e.to_string())?;
        if existing.geometry != PartGeometry::RectangularBox {
            return Err("FEM requires a rectangular solid, not preview bounds or a fillet".into());
        }
        if existing.simulation_owned != preset {
            return Err("CAD and simulation part IDs cannot overlap".into());
        }
        if !preset && (existing.dimensions_m != dims || &existing.phys.material != material) {
            return Err("FEM geometry or material does not match the current CAD revision".into());
        }
    }
    // Editing only the load reuses the existing geometry/material revision.
    if part.is_none_or(|p| p.dimensions_m != dims || &p.phys.material != material) {
        if preset {
            doc.publish_simulation_box(part_id, dims, material.clone(), 8, 12)
                .map_err(|e| e.to_string())?;
        } else {
            doc.publish_cad_part(part_id, dims, material.clone(), 8, 12)
                .map_err(|e| e.to_string())?;
        }
    }
    let input = doc
        .verified_part(part_id)
        .map_err(|e| e.to_string())?
        .clone();
    let mut study = compute_study(sim, dims, material, SOLID_CELLS)?;
    if matches!(target, StudyTarget::CheckMesh | StudyTarget::CheckCadMesh) {
        let fine = compute_study(sim, dims, material, REFINED_CELLS)?;
        let check = MeshComparison::between(&study.result, &fine.result, dims);
        study.result.mesh_convergence_verified = check.converged;
        study.result.refinement = Some(check);
    }
    let r = &study.result;
    let fem = FemAnalysisPayload {
        max_von_mises_pa: r.max_von_mises_pa,
        safety_factor: r.safety_factor,
        max_displacement_m: r.max_deflection_m,
        natural_freq_hz: r.natural_freq_hz,
    };
    fem.validate().map_err(|e| e.to_string())?;
    let uri = if preset {
        "sim://fem/beam_solution.json".to_string()
    } else if part_id == "beam" {
        // The legacy preset already owns beam_solution.json.
        "sim://fem/parts/beam_solution.json".to_string()
    } else {
        format!("sim://fem/{part_id}_solution.json")
    };
    if let Some(old) = doc.db.get_by_uri(&uri)
        && (old.metadata.get("part_id").is_none_or(|id| id != part_id)
            || doc.db.dependencies(old.id) != [input.asset_id])
    {
        return Err("FEM export URI already belongs to another asset".into());
    }
    let attached = doc
        .attach_fem_study_at(
            &input,
            fem,
            sim.preset_name(),
            r.beam_model.unwrap_or("none"),
        )
        .map_err(|e| e.to_string())?;
    let payload = study.export(sim, &attached)?;
    // The written export must bind to the exact geometry revision it was solved on.
    verify_fem_export(&attached, payload.as_bytes())?;
    let mut meta = attached.source_metadata();
    meta.insert("origin".into(), "CornerMin".into());
    meta.insert("format".into(), "fem_json".into());
    meta.insert("part_id".into(), part_id.to_string());
    meta.insert("part_revision".into(), attached.revision.to_string());
    meta.insert(
        "geometry_revision".into(),
        attached.geometry_revision.to_string(),
    );
    meta.insert("engine".into(), "fem::Tet10Mesh::solve".into());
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

/// Fail closed unless a FEM JSON export was solved on exactly `part`: the same
/// part, `geometry_revision`, analysis revision, CAD source, units, dimensions
/// and material. A convergence claim must carry its passing refinement check.
pub fn verify_fem_export(part: &PhysicalAssetRecord, payload: &[u8]) -> Result<(), String> {
    let text = std::str::from_utf8(payload).map_err(|_| "foreign FEM export: not UTF-8")?;
    let json = parse_json(text).map_err(|e| format!("foreign FEM export: unreadable JSON: {e}"))?;
    let data = json
        .as_object()
        .ok_or("foreign FEM export: not an object")?;
    let get = |key: &str| {
        data.get(key)
            .ok_or_else(|| format!("FEM export lacks {key}"))
    };
    let uint = |key: &str| {
        get(key)?
            .as_u64()
            .ok_or_else(|| format!("FEM {key} is not an integer"))
    };
    let string = |key: &str| {
        get(key)?
            .as_str()
            .ok_or_else(|| format!("FEM {key} is not text"))
    };
    let float = |key: &str| {
        get(key)?
            .as_f64()
            .ok_or_else(|| format!("FEM {key} is not a number"))
    };
    if string("part_id")? != part.part_id {
        return Err("foreign FEM export: another part".into());
    }
    let geometry = uint("geometry_revision")?;
    if geometry != part.geometry_revision {
        return Err(format!(
            "stale FEM result: geometry_revision {geometry} does not match CAD geometry_revision {}",
            part.geometry_revision
        ));
    }
    if uint("part_revision")? != part.revision
        || uint("source_asset")? != part.source.id.0
        || uint("source_version")? != part.source.version
        || string("source_sha256")? != part.source.payload_sha256
        || string("source_manifest_sha256")? != part.source.manifest_sha256
    {
        return Err("stale FEM result: solved on another CAD source revision".into());
    }
    if string("unit")? != "m"
        || string("up_axis")? != "Y"
        || string("source_unit")? != part.source_frame.unit.as_str()
        || string("source_up_axis")? != part.source_frame.up_axis.as_str()
    {
        return Err("FEM export units or frame do not match the CAD part".into());
    }
    let dims = get("dims_m")?
        .as_array()
        .ok_or("FEM dims_m is not an array")?;
    if dims.len() != 3
        || dims
            .iter()
            .zip(part.dimensions_m)
            .any(|(v, d)| v.as_f64() != Some(d))
    {
        return Err("FEM export dimensions do not match the CAD part".into());
    }
    let mat = &part.phys.material;
    if string("material")? != mat.name
        || float("youngs_modulus_pa")? != mat.youngs_modulus_pa
        || float("nu")? != mat.poisson_ratio
        || float("density_kg_m3")? != mat.density_kg_m3
        || float("yield_strength_pa")? != mat.yield_strength_pa
    {
        return Err("FEM export material does not match the CAD part".into());
    }
    verify_fem_convergence(data, mat.yield_strength_pa)?;
    // Convergence only compares two discretizations. It cannot validate the
    // stress recovery method or turn the base yield ratio into a verified one.
    if get("stress_verified")?.as_bool() != Some(false)
        || get("safety_factor_verified")?.as_bool() != Some(false)
        || string("safety_factor_basis")? != "yield_over_preview_peak"
        || string("stress_recovery")? != "element_vertex_peak"
    {
        return Err("FEM export misrepresents preview stress or safety factor".into());
    }
    let base = part
        .fem
        .as_ref()
        .ok_or("FEM part has no attached analysis")?;
    let optional = |key: &str| match get(key)? {
        Json::Null => Ok(None),
        _ => float(key).map(Some),
    };
    if float("max_von_mises_pa")? != base.max_von_mises_pa
        || float("stress_mpa")? != base.max_von_mises_pa / 1e6
        || float("max_abs_y_m")? != base.max_displacement_m
        || float("deflection_mm")? != base.max_displacement_m * 1000.0
        || float("tet_max_deflection_mm")? != base.max_displacement_m * 1000.0
        || optional("sf")? != base.safety_factor
        || optional("natural_freq_hz")? != base.natural_freq_hz
    {
        return Err("FEM export disagrees with the attached base solution".into());
    }
    Ok(())
}

/// Recomputes the convergence verdict from the exported coarse and refined
/// numbers. The self-declared `converged`, `mesh_convergence_verified` and
/// `mesh_convergence_status` must all agree with it, and the converged stress
/// and safety factor are released only from a passing refined mesh.
fn verify_fem_convergence(data: &BTreeMap<String, Json>, yield_pa: f64) -> Result<(), String> {
    let forged = |why: &str| {
        Err(format!(
            "FEM convergence claim is not backed by its refinement: {why}"
        ))
    };
    let field = |obj: &BTreeMap<String, Json>, key: &str| {
        obj.get(key)
            .cloned()
            .ok_or_else(|| format!("FEM export lacks {key}"))
    };
    let finite = |obj: &BTreeMap<String, Json>, key: &str| {
        field(obj, key)?
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("FEM {key} is not a finite number"))
    };
    let flag = |obj: &BTreeMap<String, Json>, key: &str| {
        field(obj, key)?
            .as_bool()
            .ok_or_else(|| format!("FEM {key} is not a flag"))
    };
    let cells = |obj: &BTreeMap<String, Json>| -> Result<[u64; 3], String> {
        let v = field(obj, "mesh_cells")?;
        let invalid = "FEM mesh_cells is not three positive counts";
        let [x, y, z] = v.as_array().ok_or(invalid)? else {
            return Err(invalid.into());
        };
        let count = |value: &Json| value.as_u64().filter(|&n| n > 0).ok_or(invalid);
        Ok([count(x)?, count(y)?, count(z)?])
    };
    let coarse = cells(data)?;
    let verified = flag(data, "mesh_convergence_verified")?;
    let status = field(data, "mesh_convergence_status")?;
    let status = status
        .as_str()
        .ok_or("FEM mesh_convergence_status is not text")?;
    let tol = finite(data, "mesh_convergence_tol_pct")?;
    if !(tol > 0.0 && tol <= MESH_CONVERGENCE_TOL_PCT) {
        return forged("mesh_convergence_tol_pct is outside (0, MESH_CONVERGENCE_TOL_PCT]");
    }
    let released = [
        field(data, "converged_max_von_mises_pa")?,
        field(data, "converged_sf")?,
    ];
    let refinement = field(data, "refinement")?;
    let converged = match &refinement {
        Json::Null => {
            if status != "unchecked" {
                return forged("no refinement, so mesh_convergence_status must be unchecked");
            }
            false
        }
        Json::Object(fine) => {
            let refined = cells(fine)?;
            if (0..3).any(|i| refined[i] <= coarse[i]) {
                return forged(
                    "refined mesh_cells is not finer than the solved mesh on every axis",
                );
            }
            // Each change is recomputed from the coarse result and the refined
            // mesh, so a forged percentage cannot hide a moving peak.
            let mut within = true;
            for (change, coarse_key, fine_key, scale) in [
                (
                    "peak_change_pct",
                    "max_von_mises_pa",
                    "max_von_mises_pa",
                    1.0,
                ),
                (
                    "rms_change_pct",
                    "rms_von_mises_pa",
                    "rms_von_mises_pa",
                    1.0,
                ),
                (
                    "max_y_change_pct",
                    "tet_max_deflection_mm",
                    "max_abs_y_m",
                    1e-3,
                ),
                (
                    "loaded_mean_change_pct",
                    "loaded_mean_deflection_m",
                    "loaded_mean_deflection_m",
                    1.0,
                ),
            ] {
                let base = finite(data, coarse_key)? * scale;
                let next = finite(fine, fine_key)?;
                let expected = (base > 0.0).then(|| 100.0 * (next / base - 1.0));
                let claimed = match field(fine, change)? {
                    Json::Null => None,
                    v => Some(v.as_f64().filter(|d| d.is_finite()).ok_or_else(|| {
                        format!("FEM refinement {change} is not a finite number")
                    })?),
                };
                match (claimed, expected) {
                    (Some(c), Some(e))
                        if e.is_finite() && (c - e).abs() <= 1e-9 * e.abs().max(1.0) =>
                    {
                        within &= c.abs() <= tol;
                    }
                    (None, None) => within = false,
                    _ => return forged(&format!("{change} does not match the exported meshes")),
                }
            }
            // The peak location verdict is recomputed from both exported
            // positions: a stable peak lies within half a refined cell.
            let position = |obj: &BTreeMap<String, Json>| -> Result<Option<[f64; 3]>, String> {
                match field(obj, "peak_position_m")? {
                    Json::Null => Ok(None),
                    v => finite_vec3(&v)
                        .map(Some)
                        .ok_or_else(|| "FEM peak_position_m is not three finite numbers".into()),
                }
            };
            let dims = finite_vec3(&field(data, "dims_m")?)
                .filter(|d| d.iter().all(|&x| x > 0.0))
                .ok_or("FEM dims_m is not three positive finite numbers")?;
            let stable = match (position(data)?, position(fine)?) {
                (Some(a), Some(b)) => {
                    (0..3).all(|i| (a[i] - b[i]).abs() <= 0.25 * dims[i] / refined[i] as f64)
                }
                _ => false,
            };
            if flag(fine, "peak_location_stable")? != stable {
                return forged("peak_location_stable contradicts the exported peak positions");
            }
            let converged = stable && within;
            if flag(fine, "converged")? != converged {
                return forged("refinement converged flag contradicts its own metrics");
            }
            let expected = if converged {
                "converged"
            } else {
                "unconverged"
            };
            if status != expected {
                return forged(&format!("mesh_convergence_status must be {expected}"));
            }
            if converged {
                let peak = finite(fine, "max_von_mises_pa")?;
                let sf = yield_pa / peak;
                let same = |v: &Json, want: f64| {
                    v.as_f64().is_some_and(|x| {
                        want.is_finite()
                            && x.is_finite()
                            && x > 0.0
                            && (x - want).abs() <= 1e-12 * want
                    })
                };
                if !(peak > 0.0
                    && sf.is_finite()
                    && sf > 0.0
                    && same(&released[0], peak)
                    && same(&released[1], sf))
                {
                    return forged("converged stress or safety factor is not the refined mesh's");
                }
            }
            converged
        }
        _ => return Err("FEM refinement is not an object".into()),
    };
    if verified != converged {
        return forged("mesh_convergence_verified disagrees with the refinement check");
    }
    if !converged && released.iter().any(|v| *v != Json::Null) {
        return Err("FEM export releases converged values without a refinement check".into());
    }
    Ok(())
}

/// Reads a JSON array of exactly three finite numbers.
fn finite_vec3(v: &Json) -> Option<[f64; 3]> {
    let items = v.as_array()?;
    let nums: Vec<f64> = items
        .iter()
        .map(|x| x.as_f64().filter(|n| n.is_finite()))
        .collect::<Option<_>>()?;
    <[f64; 3]>::try_from(nums).ok()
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

//! Typed Layer-3 `CapabilityPipeline` and real domain engine bridges (`host/desktop-studio`).
//!
//! Wires real `brep-kernel`, `fem`, `eda-pcb`, `rigid-body`, `path-tracer`, and `mediaio`
//! engines into Desktop Studio and executes `AgentRequest` compute operations + multi-stage
//! vertical workflows (`CAD -> FEM -> Export`, `Scene -> RigidBody -> PathTrace -> Export`)
//! with explicit `live_link::SpatialFrame` unit & axis conversions.

use std::collections::BTreeMap;
use std::path::Path;

use agent_api::{
    AgentError, AgentOperation, AgentRequest, AgentResponse, AgentSession,
    CandidateComparisonMetrics, ComparisonReport, EnhancementMetrics, FidelityMode, RenderMetrics,
    ResponsePayload,
};
use asset_db::{AssetKind, sha256_hex};
use brep_kernel::brep::{Axis, EdgePredicate, Solid};
use brep_kernel::config::{BrepConfig, BrepLimits};
use brep_kernel::fillet::fillet_edge;
use brep_kernel::step::export_step_solid;
use eda_pcb::{
    DesignRules, FootprintPlacement, Layer, Netlist, PadDef, PadLayers, PadShape, PcbBoard,
    PinDirection, PinRef, Schematic, SchematicComponent, SchematicNet, SchematicPin,
    compile_netlist, export_fab_files, run_drc,
};
use fem::{
    FemConfig, TetMesh, Vec3 as FemVec3, cantilever_fundamental_omega1, solve_cantilever_beam,
    solve_tet3d_elasticity,
};
use live_link::{
    FemAnalysisPayload, GameRigidBodyDesc, LengthUnit, LiveDocument, MaterialSpec, SpatialFrame,
    UpAxis, export_rgba_png_bytes,
};
use mediaio::denoise::{AovBuffer, DenoiseInput, ImageDenoiser, JointATrousDenoiser};
use mediaio::upscale::{UpscaleAlgorithm, upscale_rgba32f};
use mediaio::visual_eval::{CropRegion, EvalImage, evaluate, extract_crop, linear_to_srgb};
use path_tracer::bvh::{Bvh, Triangle};
use path_tracer::integrator::{RenderParams, render_candidate};
use path_tracer::material::PbrMaterial;
use path_tracer::math::Vec3 as PtVec3;
use path_tracer::scene::{Camera, DirectionalLight, Scene as PtScene};
use rigid_body::body::BodyDesc;
use rigid_body::settings::Rigid31Settings;
use rigid_body::step::World as PhysicsWorld;
use rigid_body::{Quat as RbQuat, Vec3 as RbVec3};
use studio_shell::{
    CadStudioState, EdaStudioState, SimStudioState, StudioSchema, studio_parameter_schemas,
};

const HDR_FRAME_MAGIC: &[u8; 8] = b"BSHDRF32";

pub fn default_brep_config() -> Result<BrepConfig, String> {
    BrepConfig::from_limits(BrepLimits {
        max_input_bytes: 4_194_304,
        max_output_bytes: 16_777_216,
        max_entities: 65_536,
        max_faces: 4_096,
        max_edges: 16_384,
        max_vertices: 16_384,
        max_nurbs_degree: 12,
        max_nurbs_poles: 256,
        coord_abs_max_mm: 1.0e6,
        length_min_mm: 1.0e-4,
        length_max_mm: 1.0e5,
        radius_min_mm: 1.0e-3,
        radius_max_mm: 1.0e4,
        weight_min: 1.0e-6,
        weight_max: 1.0e6,
        length_tol_mm: 1.0e-5,
        normal_tol: 1.0e-6,
        volume_abs_tol_mm3: 1.0e-4,
        volume_rel_tol: 1.0e-8,
        area_abs_tol_mm2: 1.0e-4,
        area_rel_tol: 1.0e-8,
        seed: 2026_1206,
    })
    .map_err(|e| e.to_string())
}

pub fn default_rigid_settings() -> Result<Rigid31Settings, String> {
    const RIGID_TOML: &str = "\
rigid31_box_count = 1000
rigid31_step_seconds = \"0.008333333333333333\"
rigid31_settle_steps = 2400
rigid31_observe_steps = 4800
rigid31_max_penetration_edges = \"0.01\"
rigid31_max_centre_drift_edges = \"0.05\"
rigid31_max_linear_speed = \"0.01\"
rigid31_max_angular_speed = \"0.01\"
rigid31_numeric_relative_tolerance = \"1e-10\"
rigid31_numeric_absolute_tolerance = \"1e-12\"
rigid31_fixture_dir = \"tests/fixtures\"
rigid31_artifact_subdir = \"node31-acceptance\"
rigid31_max_root_search_levels = 12
rigid31_max_bodies = 4096
rigid31_max_pairs = 65536
rigid31_max_joints = 2048
rigid31_max_steps = 20000
rigid31_max_input_bytes = 4194304
rigid31_max_output_bytes = 2147483648
rigid31_max_gjk_iterations = 64
rigid31_max_epa_iterations = 64
rigid31_max_epa_faces = 512
rigid31_solver_velocity_iterations = 24
rigid31_solver_position_iterations = 8
rigid31_probe_timeout_seconds = 60
rigid31_mass_min = \"1e-6\"
rigid31_mass_max = \"1e9\"
rigid31_inertia_min = \"1e-15\"
rigid31_inertia_max = \"1e18\"
rigid31_extent_min = \"1e-4\"
rigid31_extent_max = \"1e4\"
rigid31_coord_abs_max = \"1e6\"
rigid31_vel_abs_max = \"1e4\"
rigid31_ang_vel_abs_max = \"1e4\"
rigid31_dt_min = \"1e-6\"
rigid31_dt_max = \"0.1\"
rigid31_gravity_abs_max = \"1e3\"
rigid31_restitution_min = \"0.0\"
rigid31_restitution_max = \"1.0\"
rigid31_friction_min = \"0.0\"
rigid31_friction_max = \"10.0\"
";
    Rigid31Settings::parse_toml(RIGID_TOML).map_err(|e| e.to_string())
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
pub struct CadPipelineResult {
    pub part_id: String,
    pub step_text: String,
    pub face_count: usize,
    pub edge_count: usize,
    pub vertex_count: usize,
    pub volume_m3: f64,
    pub mass_kg: f64,
}

/// Builds a real `brep-kernel` manifold solid in `mm`/Z-up, converts physical bounds via
/// `SpatialFrame::cad_brep()` -> `SpatialFrame::rigid_body()` (`m`/Y-up), exports STEP AP214,
/// and publishes into `LiveDocument`.
pub fn execute_real_cad_solid(
    cad: &mut CadStudioState,
    doc: &mut LiveDocument,
    material: MaterialSpec,
) -> Result<CadPipelineResult, String> {
    execute_real_cad_solid_for_part(cad, doc, None, material)
}

fn execute_real_cad_solid_for_part(
    cad: &mut CadStudioState,
    doc: &mut LiveDocument,
    part_id_override: Option<&str>,
    material: MaterialSpec,
) -> Result<CadPipelineResult, String> {
    let part_id = part_id_override
        .unwrap_or_else(|| cad.solid_name())
        .to_string();
    let dims_m = [
        f64::from(cad.dims_m[0]),
        f64::from(cad.dims_m[1]),
        f64::from(cad.dims_m[2]),
    ];
    let dims_mm = SpatialFrame::rigid_body()
        .convert_dimensions(SpatialFrame::cad_brep(), dims_m)
        .map_err(|e| e.to_string())?;
    let fillet_r_mm = LengthUnit::Millimeters.from_meters(f64::from(cad.fillet_r_m));
    let cfg = default_brep_config()?;

    let base_solid = Solid::box_mm(dims_mm[0], dims_mm[1], dims_mm[2], &cfg)
        .map_err(|e| format!("brep-kernel box_mm failed: {e}"))?;
    let solid = if fillet_r_mm > 0.01 && fillet_r_mm < 0.45 * dims_mm[0].min(dims_mm[1]) {
        if let Ok(edge) = base_solid.select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: dims_mm[0],
            coord_b: dims_mm[1],
            tol: cfg.length_tol_mm,
        }) {
            fillet_edge(&base_solid, edge, fillet_r_mm, &cfg).unwrap_or(base_solid)
        } else {
            base_solid
        }
    } else {
        base_solid
    };

    let mp = solid
        .mass_properties()
        .map_err(|e| format!("brep-kernel mass_properties failed: {e}"))?;
    let step_text =
        export_step_solid(&solid, &cfg).map_err(|e| format!("brep-kernel STEP export: {e}"))?;

    let face_count = solid.faces().len();
    let edge_count = solid.edges().len();
    let vertex_count = solid.vertices().len();
    let tri_count = face_count * 2;
    let vol_m3 = LengthUnit::Millimeters.convert_volume(LengthUnit::Meters, mp.volume_mm3);

    let rec = doc
        .publish_cad_part_in_frame(
            &part_id,
            dims_mm,
            SpatialFrame::cad_brep(),
            material,
            vertex_count,
            tri_count,
        )
        .map_err(|e| e.to_string())?;

    let uri = format!("cad://exports/{part_id}.step");
    let mut meta = BTreeMap::new();
    meta.insert("format".into(), "STEP-AP214".into());
    meta.insert("engine".into(), "brep-kernel".into());
    meta.insert("part".into(), part_id.clone());
    meta.insert("unit".into(), "mm".into());
    meta.insert("up_axis".into(), "Z".into());
    meta.insert("step_faces".into(), face_count.to_string());
    meta.insert("edges".into(), edge_count.to_string());
    meta.insert("verts".into(), vertex_count.to_string());
    meta.insert("tris".into(), tri_count.to_string());
    meta.insert("volume_m3".into(), format!("{vol_m3:.9}"));

    let step_bytes = step_text.as_bytes().to_vec();
    let step_len = step_bytes.len();
    let step_id = doc.db.upsert(&uri, AssetKind::Generic, step_bytes, meta);
    let _ = doc.db.add_dependency(step_id, rec.asset_id);

    cad.apply_real_brep_metrics(face_count, vertex_count, tri_count, step_len);

    Ok(CadPipelineResult {
        part_id,
        step_text,
        face_count,
        edge_count,
        vertex_count,
        volume_m3: vol_m3,
        mass_kg: rec.phys.mass_kg,
    })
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
    if ![l_m, h_m, b_m, e_pa].into_iter().all(|v| v.is_finite() && v > 0.0) {
        return Err("FEM geometry dimensions and Young's modulus must be positive finite values".into());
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
            // Cantilever: clamp x = 0 completely, apply downward force at tip x = L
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
            // Simply supported: pin x = 0 bottom edge, roller x = L bottom edge, load midspan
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
            // End-loaded brace / truss equivalent: clamp x = 0, combined axial + shear at x = L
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

    let effective_def_m = if sim.preset_idx % 3 == 0 {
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
    let fem_json_id = doc.db.upsert(&uri, AssetKind::Generic, payload.into_bytes(), meta);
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
        let e1 = mesh.nodes[tet[1]].sub(p0);
        let e2 = mesh.nodes[tet[2]].sub(p0);
        let e3 = mesh.nodes[tet[3]].sub(p0);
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
            * ((sxx - syy).powi(2) + (syy - szz).powi(2) + (szz - sxx).powi(2)
                + 6.0 * (sxy * sxy + syz * syz + sxz * sxz)))
        .max(0.0)
        .sqrt();
        if vm.is_finite() && vm > max_vm {
            max_vm = vm;
        }
    }
    max_vm
}

fn build_eda_pcb_board(eda: &EdaStudioState) -> Result<PcbBoard, String> {
    let pitch = 2.54_f64;
    let margin = 0.50_f64;
    let board_w = (eda.width.saturating_sub(1) as f64) * pitch + 2.0 * margin;
    let board_h = (eda.height.saturating_sub(1) as f64) * pitch + 2.0 * margin;
    let cell_xy = |gx: usize, gy: usize| -> [f64; 2] {
        [gx as f64 * pitch + margin, gy as f64 * pitch + margin]
    };

    let has_any_copper = eda.top_copper.iter().any(|&c| c) || eda.bottom_copper.iter().any(|&c| c);
    let mut schematic = Schematic::new();
    schematic
        .add_component(SchematicComponent {
            refdes: "U1".to_string(),
            footprint: "HDR2".to_string(),
            value: "CTRL".to_string(),
            pins: vec![
                SchematicPin {
                    name: "VCC".to_string(),
                    direction: PinDirection::PowerIn,
                },
                SchematicPin {
                    name: "GND".to_string(),
                    direction: PinDirection::Passive,
                },
            ],
        })
        .map_err(|e| e.to_string())?;
    schematic
        .add_component(SchematicComponent {
            refdes: "J1".to_string(),
            footprint: "HDR2".to_string(),
            value: "PWR".to_string(),
            pins: vec![
                SchematicPin {
                    name: "VCC".to_string(),
                    direction: PinDirection::PowerOut,
                },
                SchematicPin {
                    name: "GND".to_string(),
                    direction: PinDirection::Passive,
                },
            ],
        })
        .map_err(|e| e.to_string())?;

    if has_any_copper {
        schematic
            .add_net(SchematicNet {
                name: "VCC".to_string(),
                pins: vec![PinRef::new("U1", "VCC"), PinRef::new("J1", "VCC")],
            })
            .map_err(|e| e.to_string())?;
        schematic
            .add_net(SchematicNet {
                name: "GND".to_string(),
                pins: vec![PinRef::new("U1", "GND"), PinRef::new("J1", "GND")],
            })
            .map_err(|e| e.to_string())?;
    }

    let netlist: Netlist = compile_netlist(&schematic).map_err(|e| e.to_string())?;
    let vcc_net = netlist.nets.iter().find(|n| n.name == "VCC").map(|n| n.id);
    let gnd_net = netlist.nets.iter().find(|n| n.name == "GND").map(|n| n.id);

    let mut board = PcbBoard::new(board_w, board_h, netlist).map_err(|e| e.to_string())?;

    let u1_vcc = cell_xy(2, 2);
    let u1_gnd = cell_xy(2, 7);
    let j1_vcc = cell_xy(13, 2);
    let j1_gnd = cell_xy(13, 7);

    board
        .add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: u1_vcc[0],
            y_mm: u1_vcc[1],
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "VCC".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
                PadDef {
                    pin: "GND".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: u1_gnd[1] - u1_vcc[1],
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
            ],
        })
        .map_err(|e| e.to_string())?;

    board
        .add_placement(FootprintPlacement {
            refdes: "J1".to_string(),
            x_mm: j1_vcc[0],
            y_mm: j1_vcc[1],
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                PadDef {
                    pin: "VCC".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: 0.0,
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
                PadDef {
                    pin: "GND".to_string(),
                    rel_x_mm: 0.0,
                    rel_y_mm: j1_gnd[1] - j1_vcc[1],
                    shape: PadShape::Circle { diameter_mm: 1.4 },
                    drill_mm: Some(0.7),
                    layers: PadLayers::ThroughHole,
                },
            ],
        })
        .map_err(|e| e.to_string())?;

    let default_net = vcc_net.or(gnd_net);
    if let Some(fallback_net) = default_net {
        for (layer, grid) in [
            (Layer::TopCopper, &eda.top_copper),
            (Layer::BottomCopper, &eda.bottom_copper),
        ] {
            for gy in 0..eda.height {
                let mut run_start: Option<usize> = None;
                for gx in 0..=eda.width {
                    let on = gx < eda.width && grid[gy * eda.width + gx];
                    match (run_start, on) {
                        (None, true) => run_start = Some(gx),
                        (Some(x0), false) => {
                            let x1 = gx - 1;
                            let net_id = if gy >= 5 {
                                gnd_net.unwrap_or(fallback_net)
                            } else {
                                vcc_net.unwrap_or(fallback_net)
                            };
                            let seg_start_x = if x0 == 3 && gy == 2 { 2 } else if x0 == 3 && gy == 7 { 2 } else { x0 };
                            let seg_end_x = if x1 == 12 && (gy == 2 || gy == 7) { 13 } else { x1 };
                            let p0 = cell_xy(seg_start_x, gy);
                            let mut p1 = cell_xy(seg_end_x, gy);
                            if (p1[0] - p0[0]).abs() < 1e-6 && (p1[1] - p0[1]).abs() < 1e-6 {
                                p1[0] += 0.20;
                            }
                            board.traces.push(eda_pcb::TraceSegment {
                                net_id,
                                layer,
                                start: p0,
                                end: p1,
                                width_mm: 0.60,
                            });
                            run_start = None;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    Ok(board)
}

/// Runs real `eda_pcb::run_drc` over the current EDA board state.
pub fn execute_real_eda_drc(eda: &mut EdaStudioState) -> Result<usize, String> {
    let board = build_eda_pcb_board(eda)?;
    let report = run_drc(&board, &DesignRules::default()).map_err(|e| e.to_string())?;
    let count = report.violations.len();
    eda.apply_real_drc_report(count, "eda-pcb::drc");
    Ok(count)
}

/// Runs real `eda_pcb::run_drc` + `eda_pcb::export_fab_files` and publishes RS-274X & Excellon to `LiveDocument`.
pub fn execute_real_eda_gerber(
    eda: &mut EdaStudioState,
    doc: &mut LiveDocument,
) -> Result<(String, String, String), String> {
    let _ = execute_real_eda_drc(eda)?;
    let board = build_eda_pcb_board(eda)?;
    let fab = export_fab_files(&board).map_err(|e| e.to_string())?;
    let gbr = if eda.active_layer == 0 {
        fab.top_copper_gbr
    } else {
        fab.bottom_copper_gbr
    };
    let drl = fab.drill_excellon;
    eda.last_gerber_bytes = gbr.len() + drl.len();

    let uri = "eda://boards/main_top.gbr".to_string();
    let mut meta = BTreeMap::new();
    meta.insert("format".into(), "rs274x".into());
    meta.insert("engine".into(), "eda-pcb::export_fab_files".into());
    meta.insert("layer".into(), eda.active_layer.to_string());
    meta.insert("drc_engine".into(), eda.drc_engine.clone());
    meta.insert("drc_violations".into(), eda.drc_violations.to_string());
    doc.db
        .upsert(&uri, AssetKind::Generic, gbr.as_bytes().to_vec(), meta);

    let mut dmeta = BTreeMap::new();
    dmeta.insert("format".into(), "excellon".into());
    dmeta.insert("engine".into(), "eda-pcb::export_fab_files".into());
    doc.db.upsert(
        "eda://boards/main.drl",
        AssetKind::Generic,
        drl.as_bytes().to_vec(),
        dmeta,
    );
    Ok((uri, gbr, drl))
}

#[derive(Debug, Clone)]
pub struct RigidBodySimOutcome {
    pub steps: usize,
    pub initial_y_m: f64,
    pub final_y_m: f64,
    pub final_vy_m_s: f64,
    pub mass_kg: f64,
}

/// Steps a real `rigid_body::World` under Y-up gravity with a static ground box and dynamic CAD body.
pub fn execute_real_rigid_body_sim(
    desc: &GameRigidBodyDesc,
    initial_height_m: f64,
    steps: usize,
    dt_s: f64,
) -> Result<RigidBodySimOutcome, String> {
    let grav = UpAxis::YUp.gravity_m_s2();
    let mut world = PhysicsWorld::new(
        default_rigid_settings()?,
        RbVec3::new(grav[0], grav[1], grav[2]),
    )
    .map_err(|e| e.to_string())?;

    let ground = BodyDesc::static_box(RbVec3::new(25.0, 0.5, 25.0), RbVec3::new(0.0, -0.5, 0.0));
    world.add_body(&ground).map_err(|e| e.to_string())?;

    let half_extents = RbVec3::new(
        desc.half_extents_m[0],
        desc.half_extents_m[1],
        desc.half_extents_m[2],
    );
    let mut dyn_desc = BodyDesc::dynamic_box(
        desc.mass_kg,
        half_extents,
        RbVec3::new(0.0, initial_height_m, 0.0),
    );
    dyn_desc.orientation = RbQuat::IDENTITY;
    dyn_desc.friction = desc.friction_coeff;
    dyn_desc.restitution = desc.restitution_coeff;
    let body_id = world.add_body(&dyn_desc).map_err(|e| e.to_string())?;

    for _ in 0..steps {
        world.step(dt_s).map_err(|e| e.to_string())?;
    }

    let body = world.arena.get(body_id).map_err(|e| e.to_string())?;
    Ok(RigidBodySimOutcome {
        steps,
        initial_y_m: initial_height_m,
        final_y_m: body.position.y,
        final_vy_m_s: body.linear_velocity.y,
        mass_kg: body.kind.mass(),
    })
}

#[derive(Debug, Clone)]
pub struct CadFemExportSpec {
    pub part_id: String,
    pub dims_mm: [f64; 3],
    pub material: MaterialSpec,
    pub tip_load_kn: f32,
}

#[derive(Debug, Clone)]
pub struct CadFemExportReport {
    pub part_id: String,
    pub volume_m3: f64,
    pub mass_kg: f64,
    pub step_bytes: usize,
    pub max_deflection_m: f64,
    pub beam_tip_deflection_m: f64,
    pub tet_max_deflection_m: f64,
    pub max_von_mises_pa: f64,
    pub fem_uri: String,
}

#[derive(Debug, Clone)]
pub struct ScenePhysicsRenderSpec {
    pub part_id: String,
    pub dims_mm: [f64; 3],
    pub material: MaterialSpec,
    pub drop_height_m: f64,
    pub physics_steps: usize,
    pub dt_s: f64,
    pub width: u32,
    pub height: u32,
    pub spp: u32,
    pub seed: u64,
    pub denoise: bool,
}

#[derive(Debug, Clone)]
pub struct ScenePhysicsRenderReport {
    pub physics: RigidBodySimOutcome,
    pub png_bytes: Vec<u8>,
    pub png_sha256: String,
    pub render_uri: String,
}

/// Typed Layer-3 host capability pipeline dispatching `AgentRequest` compute operations and
/// multi-stage engineering workflows directly to real `domains/*/*` and `platform/*` engines.
#[derive(Debug, Default)]
pub struct CapabilityPipeline;

impl CapabilityPipeline {
    pub fn new() -> Self {
        Self
    }

    pub fn parameter_schemas(&self) -> Vec<StudioSchema> {
        studio_parameter_schemas()
    }

    /// Executes `CAD (brep-kernel mm/Z-up) -> SpatialFrame (m/Y-up) -> FEM (fem) -> Export (STEP + JSON)`.
    pub fn run_cad_fem_export(
        &self,
        doc: &mut LiveDocument,
        spec: &CadFemExportSpec,
        out_dir: &Path,
    ) -> Result<CadFemExportReport, String> {
        let mut cad_state = CadStudioState::default();
        cad_state.solid_kind_idx = 0;
        let dims_m = SpatialFrame::cad_brep()
            .convert_dimensions(SpatialFrame::rigid_body(), spec.dims_mm)
            .map_err(|e| e.to_string())?;
        let dims_fem_m = SpatialFrame::cad_brep()
            .convert_dimensions(SpatialFrame::fem_meters_yup(), spec.dims_mm)
            .map_err(|e| e.to_string())?;
        cad_state.dims_m = [dims_m[0] as f32, dims_m[1] as f32, dims_m[2] as f32];
        cad_state.fillet_r_m = 0.0;

        let cad_res = execute_real_cad_solid_for_part(
            &mut cad_state,
            doc,
            Some(&spec.part_id),
            spec.material.clone(),
        )?;
        let mut sim_state = SimStudioState::default();
        sim_state.preset_idx = 0;
        sim_state.load_kn = spec.tip_load_kn;
        sim_state.stiffness_gpa = (spec.material.youngs_modulus_pa / 1.0e9) as f32;
        sim_state.length_m = dims_fem_m[0] as f32;

        let fem_res = execute_real_fem_solve_with_spec(
            &mut sim_state,
            doc,
            &spec.part_id,
            dims_fem_m,
            &spec.material,
        )?;

        std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
        std::fs::write(out_dir.join(format!("{}.step", spec.part_id)), cad_res.step_text.as_bytes())
            .map_err(|e| e.to_string())?;
        if let Some(fem_rec) = doc.db.get_by_uri(&fem_res.asset_uri) {
            std::fs::write(out_dir.join("fem_solution.json"), fem_rec.payload.as_slice())
                .map_err(|e| e.to_string())?;
        }

        Ok(CadFemExportReport {
            part_id: cad_res.part_id,
            volume_m3: cad_res.volume_m3,
            mass_kg: cad_res.mass_kg,
            step_bytes: cad_res.step_text.len(),
            max_deflection_m: fem_res.max_deflection_m,
            beam_tip_deflection_m: fem_res.beam_tip_deflection_m,
            tet_max_deflection_m: fem_res.tet_max_deflection_m,
            max_von_mises_pa: fem_res.max_von_mises_pa,
            fem_uri: fem_res.asset_uri,
        })
    }

    /// Executes `CAD -> SpatialFrame -> RigidBody -> PathTracer -> Denoise -> PNG Export`.
    pub fn run_scene_physics_pathtrace_export(
        &self,
        doc: &mut LiveDocument,
        spec: &ScenePhysicsRenderSpec,
        out_dir: &Path,
    ) -> Result<ScenePhysicsRenderReport, String> {
        let rec = doc
            .publish_cad_part_in_frame(
                &spec.part_id,
                spec.dims_mm,
                SpatialFrame::cad_brep(),
                spec.material.clone(),
                8,
                12,
            )
            .map_err(|e| e.to_string())?;
        let body_desc = doc.spawn_game_body(&spec.part_id).map_err(|e| e.to_string())?;
        let physics = execute_real_rigid_body_sim(
            &body_desc,
            spec.drop_height_m,
            spec.physics_steps,
            spec.dt_s,
        )?;

        let scene = build_box_pt_scene(
            [0.0, physics.final_y_m, 0.0],
            body_desc.half_extents_m,
            [0.82, 0.45, 0.20],
            0.35,
            0.15,
            [0.0, 2.2, 4.5],
        )?;
        let render = render_candidate(
            &scene,
            RenderParams {
                width: spec.width,
                height: spec.height,
                spp: spec.spp,
                max_depth: 4,
                seed: spec.seed,
                allow_indirect: true,
            },
        );
        let mut rgba32f = pack_vec3_rgba32f(&render.radiance);
        if spec.denoise {
            let alb32f = pack_vec3_rgba32f(&render.albedo);
            let nrm32f = pack_vec3_rgba32f(&render.normal);
            let denoiser = JointATrousDenoiser::default();
            let denoised = denoiser
                .denoise(&DenoiseInput {
                    width: spec.width,
                    height: spec.height,
                    beauty_rgba32f: &rgba32f,
                    albedo: Some(AovBuffer::rgba32f(&alb32f)),
                    normal: Some(AovBuffer::rgba32f(&nrm32f)),
                    temporal_variance: None,
                    prev_denoised_rgba32f: None,
                })
                .map_err(|e| e.to_string())?;
            rgba32f = denoised.rgba32f;
        }
        let srgb8 = linear_rgba32f_to_srgb_rgba8(&rgba32f);
        let png_bytes = export_rgba_png_bytes(spec.width, spec.height, &srgb8)?;
        let png_sha256 = sha256_hex(&png_bytes);

        std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
        std::fs::write(out_dir.join("render.png"), &png_bytes).map_err(|e| e.to_string())?;
        let render_uri = format!("renders/{}/physics_frame.png", spec.part_id);
        let mut meta = BTreeMap::new();
        meta.insert("engine".into(), "path-tracer+rigid-body".into());
        meta.insert("final_y_m".into(), format!("{:.6}", physics.final_y_m));
        let rid = doc.db.upsert(&render_uri, AssetKind::Texture, png_bytes.clone(), meta);
        let _ = doc.db.add_dependency(rid, rec.asset_id);

        Ok(ScenePhysicsRenderReport {
            physics,
            png_bytes,
            png_sha256,
            render_uri,
        })
    }

    /// Executes any `v1` `AgentRequest`, delegating protocol/L0 operations to `AgentSession` and
    /// routing compute operations (`InvokeRender`, `InvokeEnhancement`, `RunControlledComparison`)
    /// directly to real `path-tracer` and `mediaio` engines.
    pub fn execute_agent_request(
        &self,
        session: &mut AgentSession,
        req: AgentRequest,
    ) -> AgentResponse {
        let req_id = req.request_id.clone();
        if let Err(err) = session.preflight_request(&req) {
            return AgentResponse::err(req_id, &err);
        }
        let dry_run = req.dry_run;
        match req.operation {
            AgentOperation::InvokeRender {
                output_uri,
                width,
                height,
                samples_per_pixel,
                aovs,
                seed,
            } => match self.execute_real_render(
                session,
                dry_run,
                output_uri,
                width,
                height,
                samples_per_pixel,
                aovs,
                seed,
            ) {
                Ok(payload) => AgentResponse::ok(req_id, payload),
                Err(err) => AgentResponse::err(req_id, &err),
            },
            AgentOperation::InvokeEnhancement {
                input_uri,
                output_uri,
                scale_factor,
                fidelity_mode,
                algorithm,
                denoise,
            } => match self.execute_real_enhancement(
                session,
                dry_run,
                input_uri,
                output_uri,
                scale_factor,
                fidelity_mode,
                algorithm,
                denoise,
            ) {
                Ok(payload) => AgentResponse::ok(req_id, payload),
                Err(err) => AgentResponse::err(req_id, &err),
            },
            AgentOperation::RunControlledComparison { spec } => {
                match self.execute_real_comparison(session, spec) {
                    Ok(payload) => AgentResponse::ok(req_id, payload),
                    Err(err) => AgentResponse::err(req_id, &err),
                }
            }
            _ => session.execute_request(req),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_real_render(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        output_uri: String,
        width: u32,
        height: u32,
        samples_per_pixel: u32,
        aovs: Vec<String>,
        seed: u64,
    ) -> Result<ResponsePayload, AgentError> {
        let scene = build_agent_pt_scene(session)
            .map_err(|e| AgentError::ValidationFailed(format!("path-tracer scene build: {e}")))?;
        let out = render_candidate(
            &scene,
            RenderParams {
                width,
                height,
                spp: samples_per_pixel,
                max_depth: 4,
                seed,
                allow_indirect: true,
            },
        );
        let beauty32f = pack_vec3_rgba32f(&out.radiance);
        let encoded = encode_hdr_frame(width, height, &beauty32f);
        let output_sha256 = sha256_hex(&encoded);
        let byte_len = encoded.len();

        if !dry_run {
            let mut meta = BTreeMap::new();
            meta.insert("engine".into(), "path-tracer::render_candidate".into());
            meta.insert("width".into(), width.to_string());
            meta.insert("height".into(), height.to_string());
            meta.insert("spp".into(), samples_per_pixel.to_string());
            meta.insert("seed".into(), seed.to_string());
            let render_id = session.doc.db.upsert(
                output_uri.clone(),
                AssetKind::Texture,
                encoded,
                meta,
            );
            for aov in &aovs {
                let aov_vec = match aov.as_str() {
                    "albedo" => &out.albedo,
                    "normal" => &out.normal,
                    _ => &out.radiance,
                };
                let aov_bytes = encode_hdr_frame(width, height, &pack_vec3_rgba32f(aov_vec));
                let aov_id = session.doc.db.upsert(
                    format!("{output_uri}.aov.{aov}"),
                    AssetKind::Texture,
                    aov_bytes,
                    BTreeMap::new(),
                );
                let _ = session.doc.db.add_dependency(aov_id, render_id);
            }
        }

        Ok(ResponsePayload::RenderCompleted(RenderMetrics {
            output_uri,
            width,
            height,
            samples_per_pixel,
            seed,
            aovs_generated: aovs,
            output_sha256,
            byte_len,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_real_enhancement(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        input_uri: String,
        output_uri: String,
        scale_factor: u32,
        fidelity_mode: FidelityMode,
        algorithm: String,
        denoise: bool,
    ) -> Result<ResponsePayload, AgentError> {
        let input_rec = session
            .doc
            .db
            .get_by_uri(&input_uri)
            .ok_or_else(|| AgentError::UnknownEntity(input_uri.clone()))?;
        let input_id = input_rec.id;
        let (in_w, in_h, mut buf) = decode_hdr_frame(&input_rec.payload)?;

        let out_w = in_w.saturating_mul(scale_factor);
        let out_h = in_h.saturating_mul(scale_factor);
        let cap = session
            .capabilities()
            .get("enhancement.upscale_or_enhance")
            .ok_or_else(|| {
                AgentError::UnsupportedCapability("enhancement.upscale_or_enhance".to_string())
            })?;
        if out_w > cap.resource_budget.max_resolution[0]
            || out_h > cap.resource_budget.max_resolution[1]
        {
            return Err(AgentError::BudgetExceeded(format!(
                "upscaled resolution {out_w}x{out_h} exceeds budget {}x{}",
                cap.resource_budget.max_resolution[0], cap.resource_budget.max_resolution[1]
            )));
        }

        if denoise {
            let alb = session
                .doc
                .db
                .get_by_uri(&format!("{input_uri}.aov.albedo"))
                .and_then(|r| decode_hdr_frame(&r.payload).ok())
                .filter(|(w, h, _)| *w == in_w && *h == in_h)
                .map(|(_, _, d)| d);
            let nrm = session
                .doc
                .db
                .get_by_uri(&format!("{input_uri}.aov.normal"))
                .and_then(|r| decode_hdr_frame(&r.payload).ok())
                .filter(|(w, h, _)| *w == in_w && *h == in_h)
                .map(|(_, _, d)| d);
            let denoiser = JointATrousDenoiser::default();
            let denoised = denoiser
                .denoise(&DenoiseInput {
                    width: in_w,
                    height: in_h,
                    beauty_rgba32f: &buf,
                    albedo: alb.as_deref().map(AovBuffer::rgba32f),
                    normal: nrm.as_deref().map(AovBuffer::rgba32f),
                    temporal_variance: None,
                    prev_denoised_rgba32f: None,
                })
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            buf = denoised.rgba32f;
        }

        if scale_factor > 1 {
            let algo = match algorithm.to_ascii_lowercase().as_str() {
                "mitchell" | "mitchell_netravali" => UpscaleAlgorithm::MitchellNetravali,
                "edge" | "edge_directed" => UpscaleAlgorithm::EdgeDirected,
                _ => UpscaleAlgorithm::Lanczos3,
            };
            buf = upscale_rgba32f(&buf, in_w, in_h, out_w, out_h, algo, 1)
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        }

        let encoded = encode_hdr_frame(out_w, out_h, &buf);
        let output_sha256 = sha256_hex(&encoded);

        if !dry_run {
            let mut meta = BTreeMap::new();
            meta.insert("engine".into(), "mediaio::upscale+denoise".into());
            meta.insert("algorithm".into(), algorithm.clone());
            meta.insert("fidelity_mode".into(), fidelity_mode.as_str().to_string());
            let out_id = session.doc.db.upsert(
                output_uri.clone(),
                AssetKind::Texture,
                encoded,
                meta,
            );
            let _ = session.doc.db.add_dependency(out_id, input_id);
        }

        Ok(ResponsePayload::EnhancementCompleted(EnhancementMetrics {
            input_uri,
            output_uri,
            output_width: out_w,
            output_height: out_h,
            fidelity_mode,
            algorithm,
            denoised: denoise,
            output_sha256,
        }))
    }

    fn execute_real_comparison(
        &self,
        session: &AgentSession,
        spec: agent_api::ControlledComparisonSpec,
    ) -> Result<ResponsePayload, AgentError> {
        let ref_rec = session
            .doc
            .db
            .get_by_uri(&spec.reference_uri)
            .ok_or_else(|| AgentError::UnknownEntity(spec.reference_uri.clone()))?;
        let (ref_w, ref_h, ref_f32) = decode_hdr_frame(&ref_rec.payload)?;
        let ref_full = EvalImage::from_linear_rgba32f(ref_w, ref_h, &ref_f32)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let ref_eval = match spec.roi_crop {
            Some([x, y, width, height]) => extract_crop(
                &ref_full,
                CropRegion {
                    x,
                    y,
                    width,
                    height,
                },
            )
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?,
            None => ref_full,
        };

        let mut candidates = Vec::with_capacity(spec.candidate_uris.len());
        let mut all_passed = true;

        for cand_uri in &spec.candidate_uris {
            let cand_rec = session
                .doc
                .db
                .get_by_uri(cand_uri)
                .ok_or_else(|| AgentError::UnknownEntity(cand_uri.clone()))?;
            let (cand_w, cand_h, cand_f32) = decode_hdr_frame(&cand_rec.payload)?;
            let cand_full = EvalImage::from_linear_rgba32f(cand_w, cand_h, &cand_f32)
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            let cand_eval = match spec.roi_crop {
                Some([x, y, width, height]) => extract_crop(
                    &cand_full,
                    CropRegion {
                        x,
                        y,
                        width,
                        height,
                    },
                )
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?,
                None => cand_full,
            };

            let vm = evaluate(&ref_eval, &cand_eval)
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            let all_metrics = [
                ("rmse", vm.rmse),
                ("psnr_db", vm.psnr_db.min(99.0)),
                ("ssim", vm.ssim),
                ("ms_ssim", vm.ms_ssim),
                ("edge_similarity", vm.gradient_similarity),
                ("gradient_similarity", vm.gradient_similarity),
                ("ciede2000", vm.ciede2000_mean),
                ("silhouette_iou", vm.silhouette_iou),
            ];

            let mut computed = BTreeMap::new();
            if spec.metrics.is_empty() {
                for (k, v) in all_metrics {
                    computed.insert(k.to_string(), v);
                }
            } else {
                for name in &spec.metrics {
                    let Some((_, val)) = all_metrics.iter().find(|(k, _)| *k == name) else {
                        return Err(AgentError::ValidationFailed(format!(
                            "unsupported comparison metric '{name}'"
                        )));
                    };
                    computed.insert(name.clone(), *val);
                }
            }

            let mut failed_checks = Vec::new();
            for (metric_name, &threshold) in &spec.pass_thresholds {
                let Some(&val) = computed.get(metric_name) else {
                    failed_checks.push(format!("missing metric {metric_name}"));
                    continue;
                };
                let lower_better = matches!(metric_name.as_str(), "rmse" | "ciede2000");
                let ok = if lower_better {
                    val <= threshold
                } else {
                    val >= threshold
                };
                if !ok {
                    failed_checks.push(format!(
                        "{metric_name} {val:.4} failed threshold {threshold:.4}"
                    ));
                }
            }
            let passed = failed_checks.is_empty();
            if !passed {
                all_passed = false;
            }
            candidates.push(CandidateComparisonMetrics {
                candidate_uri: cand_uri.clone(),
                metrics: computed,
                passed,
                failed_checks,
            });
        }

        Ok(ResponsePayload::ComparisonCompleted(ComparisonReport {
            comparison_id: spec.comparison_id,
            reference_uri: spec.reference_uri,
            locked_seed: spec.locked_seed,
            fidelity_mode: spec.fidelity_mode,
            candidates,
            all_passed,
        }))
    }
}

fn push_pt_box(
    tris: &mut Vec<Triangle>,
    center: [f64; 3],
    half_ext: [f64; 3],
    material_id: u32,
) -> Result<(), String> {
    let [cx, cy, cz] = center;
    let [hx, hy, hz] = half_ext;
    let c = [
        PtVec3::new(cx - hx, cy - hy, cz - hz),
        PtVec3::new(cx + hx, cy - hy, cz - hz),
        PtVec3::new(cx + hx, cy + hy, cz - hz),
        PtVec3::new(cx - hx, cy + hy, cz - hz),
        PtVec3::new(cx - hx, cy - hy, cz + hz),
        PtVec3::new(cx + hx, cy - hy, cz + hz),
        PtVec3::new(cx + hx, cy + hy, cz + hz),
        PtVec3::new(cx - hx, cy + hy, cz + hz),
    ];
    let quads = [
        [4, 5, 6, 7],
        [1, 0, 3, 2],
        [0, 4, 7, 3],
        [5, 1, 2, 6],
        [7, 6, 2, 3],
        [0, 1, 5, 4],
    ];
    for [a, b, c_i, d] in quads {
        tris.push(
            Triangle::from_vertices_flat(c[a], c[b], c[c_i], material_id, 1.0e5)
                .map_err(|e| format!("{e:?}"))?,
        );
        tris.push(
            Triangle::from_vertices_flat(c[a], c[c_i], c[d], material_id, 1.0e5)
                .map_err(|e| format!("{e:?}"))?,
        );
    }
    Ok(())
}

fn build_box_pt_scene(
    center: [f64; 3],
    half_ext: [f64; 3],
    albedo: [f64; 3],
    roughness: f64,
    metallic: f64,
    cam_eye: [f64; 3],
) -> Result<PtScene, String> {
    let ground_mat = PbrMaterial::new(PtVec3::new(0.45, 0.48, 0.52), 0.0, 0.85, 0.5, PtVec3::ZERO)
        .map_err(|e| format!("{e:?}"))?;
    let box_mat = PbrMaterial::new(
        PtVec3::new(albedo[0], albedo[1], albedo[2]),
        metallic,
        roughness.max(0.05),
        1.0,
        PtVec3::ZERO,
    )
    .map_err(|e| format!("{e:?}"))?;

    let mut tris = Vec::new();
    push_pt_box(&mut tris, [0.0, -0.05, 0.0], [10.0, 0.05, 10.0], 0)?;
    push_pt_box(&mut tris, center, half_ext, 1)?;
    let bvh = Bvh::build(tris, 65_536, 1.0e5).map_err(|e| format!("{e:?}"))?;

    Ok(PtScene {
        camera: Camera {
            eye: PtVec3::new(cam_eye[0], cam_eye[1], cam_eye[2]),
            look_at: PtVec3::new(center[0], center[1], center[2]),
            up: PtVec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 45.0,
        },
        materials: vec![ground_mat, box_mat],
        bvh,
        lights: Vec::new(),
        sun: Some(DirectionalLight {
            to_light: PtVec3::new(0.4, 0.8, 0.3),
            radiance: PtVec3::new(2.2, 2.1, 1.9),
        }),
        env_radiance: PtVec3::new(0.18, 0.24, 0.32),
    })
}

fn build_agent_pt_scene(session: &AgentSession) -> Result<PtScene, String> {
    let ground_mat = PbrMaterial::new(PtVec3::new(0.35, 0.38, 0.42), 0.0, 0.85, 0.5, PtVec3::ZERO)
        .map_err(|e| format!("{e:?}"))?;
    let mut materials = vec![ground_mat];
    let mut tris = Vec::new();
    push_pt_box(&mut tris, [0.0, -0.05, 0.0], [12.0, 0.05, 12.0], 0)?;

    let mut look_target = [0.0_f64, 0.8, 0.0];
    let mut first = true;
    for (ent_id, ent) in session.entities() {
        let mat = session.materials().get(ent_id);
        let pbr = if let Some(m) = mat {
            PbrMaterial::new(
                PtVec3::new(m.base_color[0], m.base_color[1], m.base_color[2]),
                m.metallic,
                m.roughness.max(0.05),
                1.0,
                PtVec3::ZERO,
            )
            .map_err(|e| format!("{e:?}"))?
        } else {
            PbrMaterial::new(PtVec3::new(0.7, 0.72, 0.76), 0.0, 0.5, 1.0, PtVec3::ZERO)
                .map_err(|e| format!("{e:?}"))?
        };
        let mat_idx = materials.len() as u32;
        materials.push(pbr);
        push_pt_box(
            &mut tris,
            ent.pos,
            [ent.scale[0] * 0.5, ent.scale[1] * 0.5, ent.scale[2] * 0.5],
            mat_idx,
        )?;
        if first {
            look_target = ent.pos;
            first = false;
        }
    }

    let sun = session.lights().values().next().map(|l| DirectionalLight {
        to_light: PtVec3::new(
            -l.direction_or_pos[0],
            -l.direction_or_pos[1],
            -l.direction_or_pos[2],
        ),
        radiance: PtVec3::new(
            l.color_rgb[0] * l.intensity * 2.0,
            l.color_rgb[1] * l.intensity * 2.0,
            l.color_rgb[2] * l.intensity * 2.0,
        ),
    }).or(Some(DirectionalLight {
        to_light: PtVec3::new(0.4, 0.8, 0.3),
        radiance: PtVec3::new(2.0, 1.9, 1.8),
    }));

    let bvh = Bvh::build(tris, 65_536, 1.0e5).map_err(|e| format!("{e:?}"))?;
    Ok(PtScene {
        camera: Camera {
            eye: PtVec3::new(look_target[0], look_target[1] + 1.8, look_target[2] + 4.8),
            look_at: PtVec3::new(look_target[0], look_target[1], look_target[2]),
            up: PtVec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 45.0,
        },
        materials,
        bvh,
        lights: Vec::new(),
        sun,
        env_radiance: PtVec3::new(0.20, 0.25, 0.35),
    })
}

fn pack_vec3_rgba32f(pixels: &[PtVec3]) -> Vec<f32> {
    let mut out = Vec::with_capacity(pixels.len() * 4);
    for p in pixels {
        out.push(p.x as f32);
        out.push(p.y as f32);
        out.push(p.z as f32);
        out.push(1.0);
    }
    out
}

fn linear_rgba32f_to_srgb_rgba8(rgba32f: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba32f.len());
    for px in rgba32f.chunks_exact(4) {
        out.push((linear_to_srgb(px[0]) * 255.0).round().clamp(0.0, 255.0) as u8);
        out.push((linear_to_srgb(px[1]) * 255.0).round().clamp(0.0, 255.0) as u8);
        out.push((linear_to_srgb(px[2]) * 255.0).round().clamp(0.0, 255.0) as u8);
        out.push((px[3].clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    out
}

fn encode_hdr_frame(width: u32, height: u32, rgba32f: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + rgba32f.len() * 4);
    out.extend_from_slice(HDR_FRAME_MAGIC);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    for &v in rgba32f {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn decode_hdr_frame(payload: &[u8]) -> Result<(u32, u32, Vec<f32>), AgentError> {
    if payload.len() < 16 || &payload[0..8] != HDR_FRAME_MAGIC {
        return Err(AgentError::ValidationFailed(
            "image payload missing BSHDRF32 header".to_string(),
        ));
    }
    let width = u32::from_le_bytes(payload[8..12].try_into().unwrap());
    let height = u32::from_le_bytes(payload[12..16].try_into().unwrap());
    let expected_floats = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| AgentError::ValidationFailed("image dimension overflow".to_string()))?;
    let expected_bytes = expected_floats
        .checked_mul(4)
        .ok_or_else(|| AgentError::ValidationFailed("image byte overflow".to_string()))?;
    let body = &payload[16..];
    if body.len() != expected_bytes {
        return Err(AgentError::ValidationFailed(format!(
            "HDR frame payload length {} != expected {expected_bytes}",
            body.len()
        )));
    }
    let mut out = Vec::with_capacity(expected_floats);
    for chunk in body.chunks_exact(4) {
        out.push(f32::from_le_bytes(chunk.try_into().unwrap()));
    }
    Ok((width, height, out))
}

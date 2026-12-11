//! Typed Layer-3 `CapabilityPipeline` and real domain engine bridges (`host/desktop-studio`).
//!
//! Wires real `brep-kernel`, `fem`, `eda-pcb`, `rigid-body`, `path-tracer`, and `mediaio`
//! engines into Desktop Studio and executes `AgentRequest` compute operations + multi-stage
//! vertical workflows (`CAD -> FEM -> Export`, `Scene -> RigidBody -> PathTrace -> Export`)
//! with explicit `live_link::SpatialFrame` unit & axis conversions.

use std::collections::BTreeMap;
use std::f64::consts::TAU;
use std::fmt::Write as _;
use std::path::Path;

use adaptive_geom::optimize::{
    analyze_acmr, build_meshlets, optimize_mesh_pipeline, simplify_qem,
};
use adaptive_geom::{ParametricSolidKind, SourceMesh};
use agent_api::{
    AgentError, AgentOperation, AgentRequest, AgentResponse, AgentSession, BackendDescriptor,
    BackendExecutionReport, CandidateComparisonMetrics, CapabilityRegistry, ComparisonReport,
    EnhancementMetrics, FidelityMode, JsonValue, RenderMetrics, ResponsePayload,
};
use asset_db::{
    AssetDb, AssetId, AssetKind, DEFAULT_MAX_DECOMPRESSED_BYTES, PackedCsrGraph,
    PackedCsrGraphSnapshot, decode_rkyv_lz4, encode_rkyv_lz4, sha256_hex,
};
use audio_dsp::block::Block;
use audio_dsp::effect::{BiquadEffect, DelayEffect, GainEffect};
use audio_dsp::graph::{MixerGraph, NodeId, NodeKind};
use audio_dsp::midi::{MidiNote, schedule_notes};
use audio_dsp::processor::Processor;
use audio_dsp::sink::{NullSink, Sink};
use brep_kernel::brep::{Axis, EdgePredicate, Solid};
use brep_kernel::config::{BrepConfig, BrepLimits};
use brep_kernel::fillet::fillet_edge;
use brep_kernel::step::export_step_solid;
use cam::{
    BackplotConfig, BackplotReport, ContourSide, CuttingParams, Operation, PocketStrategy,
    Polygon2D, StockSpec, ToolSpec, export_gcode_rs274, generate_toolpath,
    simulate_and_verify_gcode,
};
use code_editor::{CstDocument, SyntaxLanguage, TextBuffer};
use eda_pcb::{
    DesignRules, FootprintPlacement, Layer, Netlist, PadDef, PadLayers, PadShape, PcbBoard,
    PinDirection, PinRef, Schematic, SchematicComponent, SchematicNet, SchematicPin,
    compile_netlist, export_fab_files, run_drc,
};
use fem::{
    CsrBuilder, FemConfig, HyperelasticModel, NonlinearFemConfig, NonlinearFemResult, TetMesh,
    Vec3 as FemVec3, cantilever_fundamental_omega1, solve_cantilever_beam, solve_tet3d_elasticity,
    solve_tet3d_nonlinear_nedo,
};
use gis_core::{Crs, DemGrid, LonLat, UtmCoord, reproject_point, wgs84_to_utm};
use gpu::compute_rt::{
    GpuRtMaterial, GpuRtTriangle, INVALID_ID, MAT_DIFFUSE, RtCamera, RtEnvironment,
    RtRenderOptions, RtRenderParams, RtScene,
};
use live_link::{
    FemAnalysisPayload, GameRigidBodyDesc, LengthUnit, LiveDocument, MaterialSpec, PlayableLevel,
    SpatialFrame, UpAxis, export_binary_stl_bytes, export_rgba_png_bytes,
};
use mediaio::denoise::{AovBuffer, DenoiseInput, ImageDenoiser, JointATrousDenoiser};
use mediaio::upscale::{UpscaleAlgorithm, upscale_rgba32f};
use mediaio::visual_eval::{CropRegion, EvalImage, evaluate, extract_crop, linear_to_srgb};
use mesh_kernel::predicates::{
    incircle, insphere, orient2d, orient3d, point_in_tetrahedron,
};
use mesh_kernel::spatial::{RayCulling, SpatialMeshQuery};
use mesh_kernel::vec3::Vec3 as MkVec3;
use nodegraph::value::{Value as NgValue, ValueType as NgValueType};
use nodegraph::wasm_sandbox::{WasmLimits, WasmNodeSandbox, WasmiSandbox};
use numerics::dense::{DMatrix, DVector};
use numerics::fft::{Complex as NumComplex, FftPlan};
use numerics::nedo::{MeshFairingProblem, NedoConfig, compare_fairing_solvers};
use numerics::sparse::CsrMatrix as NumCsrMatrix;
use path_tracer::bvh::{Bvh, Triangle};
use path_tracer::cpu_rt::cpu_trace_with_accel;
use path_tracer::embree_rt::{CpuRtBackend, build_cpu_rt_accel};
use path_tracer::integrator::{RenderParams, render_candidate};
use path_tracer::material::PbrMaterial;
use path_tracer::math::Vec3 as PtVec3;
use path_tracer::scene::{Camera, DirectionalLight, Scene as PtScene};
use rigid_body::body::BodyDesc;
use rigid_body::rapier_backend::RigidBackend;
use rigid_body::settings::Rigid31Settings;
use rigid_body::step::World as PhysicsWorld;
use rigid_body::{Quat as RbQuat, Vec3 as RbVec3};
use semantic_index::{Lang, SemanticIndex};
use soft_body::{
    ClothMatParams, NedoExecMode, NedoSoftBodyBackend, NedoSoftBodyConfig, NedoSoftBodyProblem,
    NedoSoftBodyReport, SoftBodyConfig,
};
use studio_shell::{
    AudioMasterFx, AudioPatternState, CadStudioState, EdaStudioState, GeoStudioState,
    SimStudioState, StudioSchema, studio_parameter_schemas,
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
pub struct CadCamDeliverableResult {
    pub cad: CadPipelineResult,
    pub stl_bytes: Vec<u8>,
    pub gcode_text: String,
    pub backplot: BackplotReport,
}

/// Generates and backplot-verifies real 2.5D RS-274 CNC G-code using `domains/cad/cam`
/// from `CadStudioState` dimensions (`SpatialFrame::rigid_body()` -> `SpatialFrame::cad_brep()` mm).
pub fn execute_real_cad_gcode(
    cad: &mut CadStudioState,
    doc: &mut LiveDocument,
) -> Result<(String, String, BackplotReport), String> {
    let part_id = cad.solid_name();
    let dims_m = [
        f64::from(cad.dims_m[0]),
        f64::from(cad.dims_m[1]),
        f64::from(cad.dims_m[2]),
    ];
    let dims_mm = SpatialFrame::rigid_body()
        .convert_dimensions(SpatialFrame::cad_brep(), dims_m)
        .map_err(|e| e.to_string())?;

    let dx_mm = dims_mm[0].max(20.0);
    let dy_mm = dims_mm[1].max(20.0);
    let dz_mm = dims_mm[2].max(10.0);
    let tool_diam_mm = 6.0_f64.min(dx_mm.min(dy_mm) * 0.25).max(1.0);
    let margin = (tool_diam_mm * 2.0).max(12.0);
    let stock_w = dx_mm + 2.0 * margin;
    let stock_h = dy_mm + 2.0 * margin;
    let cut_depth = (dz_mm * 0.2).clamp(2.0, 5.0);

    let stock = StockSpec::new(0.0, stock_w, 0.0, stock_h, 0.0, -dz_mm)
        .map_err(|e| format!("cam StockSpec: {e}"))?;
    let tool = ToolSpec::new(1, tool_diam_mm, (dz_mm + 5.0).max(20.0))
        .map_err(|e| format!("cam ToolSpec: {e}"))?;
    let params = CuttingParams {
        stepover_mm: (tool_diam_mm * 0.4).max(0.5),
        stepdown_mm: (cut_depth * 0.5).max(1.0),
        safe_z_mm: 5.0,
        feed_xy_mm_min: 600.0,
        feed_z_mm_min: 200.0,
        spindle_rpm: 12_000,
        lead_in_radius_mm: (tool_diam_mm * 0.15).max(0.25),
    };

    let outer_poly = Polygon2D::rect(margin, margin, margin + dx_mm, margin + dy_mm)
        .map_err(|e| format!("cam outer Polygon2D: {e}"))?;
    let mut ops = vec![Operation::Contour2D {
        profile: outer_poly,
        side: ContourSide::Outer,
        z_top: 0.0,
        z_bottom: -cut_depth,
    }];

    // Add a central weight-reduction pocket when part footprint allows safe wall thickness.
    if dx_mm >= 6.0 * tool_diam_mm && dy_mm >= 6.0 * tool_diam_mm {
        let wall = (dx_mm.min(dy_mm) * 0.22).max(tool_diam_mm * 1.5);
        let pocket_poly = Polygon2D::rect(
            margin + wall,
            margin + wall,
            margin + dx_mm - wall,
            margin + dy_mm - wall,
        )
        .map_err(|e| format!("cam pocket Polygon2D: {e}"))?;
        let pocket_depth = (cut_depth * 0.75).max(1.0);
        ops.push(Operation::Pocket2D {
            boundary: pocket_poly,
            islands: Vec::new(),
            strategy: PocketStrategy::OffsetContour,
            z_top: 0.0,
            z_bottom: -pocket_depth,
        });
    }

    let toolpath = generate_toolpath(&stock, &tool, &params, &ops)
        .map_err(|e| format!("cam generate_toolpath: {e}"))?;
    let gcode =
        export_gcode_rs274(&toolpath).map_err(|e| format!("cam export_gcode_rs274: {e}"))?;

    let cell_mm = ((stock_w * stock_h) / 160_000.0).sqrt().max(0.5);
    let backplot = simulate_and_verify_gcode(
        &gcode,
        &stock,
        &tool,
        &ops,
        &BackplotConfig {
            cell_mm,
            gouge_tol_mm: 0.05,
        },
    )
    .map_err(|e| format!("cam simulate_and_verify_gcode: {e}"))?;
    if backplot.gouge_count > 0 || backplot.rapid_crash_count > 0 {
        return Err(format!(
            "CAM backplot failed verification: gouges={}, rapid_crashes={}",
            backplot.gouge_count, backplot.rapid_crash_count
        ));
    }
    if backplot.removed_volume_mm3 <= 0.0 {
        return Err("CAM backplot removed zero material".to_string());
    }

    let bytes = gcode.as_bytes().to_vec();
    cad.last_gcode_bytes = bytes.len();
    let uri = format!("cad://cam/{part_id}.nc");
    let mut meta = BTreeMap::new();
    meta.insert("format".into(), "RS274-GCODE".into());
    meta.insert("engine".into(), "cam::generate_toolpath+backplot".into());
    meta.insert("part".into(), part_id.to_string());
    meta.insert("unit".into(), "mm".into());
    meta.insert("cut_moves".into(), backplot.cut_move_count.to_string());
    meta.insert("rapid_moves".into(), backplot.rapid_move_count.to_string());
    meta.insert("gouge_count".into(), backplot.gouge_count.to_string());
    meta.insert(
        "rapid_crash_count".into(),
        backplot.rapid_crash_count.to_string(),
    );
    meta.insert(
        "removed_volume_mm3".into(),
        format!("{:.3}", backplot.removed_volume_mm3),
    );
    doc.db.upsert(&uri, AssetKind::Generic, bytes, meta);

    Ok((uri, gcode, backplot))
}

/// Executes full real CAD/CAM deliverables: `brep-kernel` B-Rep STEP AP214, binary STL,
/// and `domains/cad/cam` toolpath + RS-274 G-code + backplot verification.
pub fn execute_real_cad_cam_bundle(
    cad: &mut CadStudioState,
    doc: &mut LiveDocument,
    material: MaterialSpec,
) -> Result<CadCamDeliverableResult, String> {
    let cad_res = execute_real_cad_solid(cad, doc, material)?;

    let kind = match cad.solid_kind_idx % 3 {
        0 => ParametricSolidKind::FilletedBracket,
        1 => ParametricSolidKind::FlangedPlate,
        _ => ParametricSolidKind::ChamferedBlock,
    };
    let mesh = SourceMesh::parametric_solid(kind, cad.dims_m, cad.fillet_r_m, 6)?;
    let stl_bytes = export_binary_stl_bytes(&cad_res.part_id, &mesh.positions, &mesh.indices)?;
    cad.last_stl_bytes = stl_bytes.len();
    cad.last_tri_count = mesh.indices.len();
    let stl_uri = format!("cad://mfg/{}.stl", cad_res.part_id);
    let mut stl_meta = BTreeMap::new();
    stl_meta.insert("format".into(), "binary_stl".into());
    stl_meta.insert("tris".into(), mesh.indices.len().to_string());
    doc.db
        .upsert(&stl_uri, AssetKind::Generic, stl_bytes.clone(), stl_meta);

    let (_nc_uri, gcode_text, backplot) = execute_real_cad_gcode(cad, doc)?;

    Ok(CadCamDeliverableResult {
        cad: cad_res,
        stl_bytes,
        gcode_text,
        backplot,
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
pub struct GeoPipelineResult {
    pub level: PlayableLevel,
    pub svg_uri: String,
    pub svg_text: String,
    pub utm_zone: u8,
    pub origin_utm: UtmCoord,
    pub origin_wgs84: LonLat,
    pub roundtrip_err_deg: f64,
    pub mean_slope_deg: f64,
}

fn geo_preset_anchor_wgs84(preset: &str) -> LonLat {
    match preset {
        "alpine_ridge" => LonLat::new(-121.7603, 46.8523),
        "volcanic_caldera" => LonLat::new(-122.1090, 42.9446),
        _ => LonLat::new(-112.1129, 36.1069),
    }
}

fn build_real_geo_dem_grid(
    geo: &GeoStudioState,
) -> Result<(DemGrid, LonLat, UtmCoord, f64), String> {
    let preset = geo.preset_name();
    let origin_wgs84 = geo_preset_anchor_wgs84(preset);
    let origin_utm = wgs84_to_utm(origin_wgs84);
    let (rt_lon, rt_lat) = reproject_point(
        origin_utm.easting_m,
        origin_utm.northing_m,
        Crs::Utm {
            zone: origin_utm.zone,
            northern: origin_utm.northern,
        },
        Crs::Wgs84,
    );
    let roundtrip_err_deg = (rt_lon - origin_wgs84.lon_deg)
        .abs()
        .max((rt_lat - origin_wgs84.lat_deg).abs());

    let size = 33usize;
    let cellsize = 30.0_f64;
    let half_span = 0.5 * (size as f64) * cellsize;
    let xllcorner = origin_utm.easting_m - half_span;
    let yllcorner = origin_utm.northing_m - half_span;

    let phase_a = ((geo.seed.wrapping_mul(6364136223846793005).wrapping_add(1)) % 1000) as f64
        * 0.00628;
    let phase_b = (((geo.seed >> 12)
        .wrapping_mul(1442695040888963407)
        .wrapping_add(7))
        % 1000) as f64
        * 0.00628;

    let denom = (size - 1) as f64;
    let mut data = Vec::with_capacity(size * size);
    for r in 0..size {
        let ny = (r as f64 / denom) * 2.0 - 1.0;
        for c in 0..size {
            let nx = (c as f64 / denom) * 2.0 - 1.0;
            let elev = match preset {
                "alpine_ridge" => {
                    let ridge =
                        (1.0 - (ny - 0.22 * (nx * 3.1 + phase_a).sin()).abs()).max(0.0);
                    let detail = 0.25 * (nx * 5.0 + phase_a).sin() * (ny * 4.5 + phase_b).cos()
                        + 0.12 * ((nx + ny) * 9.0 + phase_b).sin();
                    400.0 + 950.0 * ridge.powf(1.35) + 180.0 * detail
                }
                "volcanic_caldera" => {
                    let dist = (nx * nx + ny * ny).sqrt();
                    let cone = (1.0 - dist * 0.88).max(0.0) * 1200.0;
                    let crater = (-((dist - 0.05) / 0.24).powi(2)).exp() * 520.0;
                    let rim = (-((dist - 0.30) / 0.11).powi(2)).exp() * 260.0;
                    let flutes =
                        65.0 * (nx.atan2(ny) * 7.0 + phase_a).sin() * dist.min(1.0);
                    320.0 + cone + rim - crater + flutes
                }
                _ => {
                    let meander = 0.26 * (ny * 2.8 + phase_a).sin()
                        + 0.09 * (ny * 6.0 + phase_b).cos();
                    let dist_river = (nx - meander).abs();
                    let canyon_cut = (-((dist_river) / 0.20).powi(2)).exp() * 580.0;
                    let terrace = 110.0 * (dist_river * 10.0).sin().abs();
                    let plateau = 780.0 + 70.0 * (nx * 3.0 + phase_b).cos() * (ny * 3.0).sin();
                    (plateau + terrace - canyon_cut).max(40.0)
                }
            };
            data.push(elev);
        }
    }

    let dem = DemGrid {
        ncols: size,
        nrows: size,
        xllcorner,
        yllcorner,
        cellsize,
        nodata: -9999.0,
        data,
    };
    Ok((dem, origin_wgs84, origin_utm, roundtrip_err_deg))
}

fn render_dem_contour_svg_gis(
    title: &str,
    dem: &DemGrid,
    biome_label: &str,
    origin_wgs84: LonLat,
    origin_utm: UtmCoord,
    mean_slope_deg: f64,
) -> Result<String, String> {
    if dem.ncols < 2 || dem.nrows < 2 {
        return Err("DemGrid contour SVG requires at least 2x2 grid".into());
    }
    let mut min_h = f64::INFINITY;
    let mut max_h = f64::NEG_INFINITY;
    for &h in &dem.data {
        if !h.is_finite() {
            return Err("DemGrid contains non-finite elevation".into());
        }
        min_h = min_h.min(h);
        max_h = max_h.max(h);
    }
    let span = (max_h - min_h).max(1e-4);

    let (mx, my, mw, mh) = (40.0_f64, 68.0_f64, 590.0_f64, 470.0_f64);
    let cell_w = mw / (dem.ncols - 1) as f64;
    let cell_h = mh / (dem.nrows - 1) as f64;

    let mut out = String::with_capacity(dem.data.len() * 48 + 2048);
    out.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"800\" height=\"600\" viewBox=\"0 0 800 600\">\n");
    out.push_str("<rect width=\"800\" height=\"600\" fill=\"#0f141e\"/>\n");
    out.push_str("<rect x=\"16\" y=\"16\" width=\"768\" height=\"568\" rx=\"8\" fill=\"#151c2a\" stroke=\"#3a4b68\" stroke-width=\"2\"/>\n");
    let _ = writeln!(
        out,
        "<text x=\"40\" y=\"46\" fill=\"#e8f1ff\" font-family=\"monospace\" font-size=\"17\" font-weight=\"bold\">BROADSWORD GIS TOPO: {} [{}]</text>",
        title.trim(),
        biome_label.trim()
    );

    for r in 0..(dem.nrows - 1) {
        for c in 0..(dem.ncols - 1) {
            let h_avg = 0.25
                * (dem.data[r * dem.ncols + c]
                    + dem.data[r * dem.ncols + c + 1]
                    + dem.data[(r + 1) * dem.ncols + c]
                    + dem.data[(r + 1) * dem.ncols + c + 1]);
            let t = ((h_avg - min_h) / span).clamp(0.0, 1.0);
            let cr = (28.0 + t * 145.0).round() as u8;
            let cg = (62.0 + t * 130.0).round() as u8;
            let cb = (56.0 + t * 90.0).round() as u8;
            let x = mx + c as f64 * cell_w;
            let y = my + r as f64 * cell_h;
            let _ = writeln!(
                out,
                "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"rgb({cr},{cg},{cb})\"/>",
                cell_w + 0.6,
                cell_h + 0.6
            );
        }
    }

    const CONTOUR_LEVELS: usize = 8;
    for lvl in 1..CONTOUR_LEVELS {
        let iso = min_h + span * (lvl as f64 / CONTOUR_LEVELS as f64);
        let major = lvl % 2 == 0;
        let stroke = if major { "#f4e8b8" } else { "#22303c" };
        let sw = if major { "1.4" } else { "0.8" };

        for r in 0..(dem.nrows - 1) {
            for c in 0..(dem.ncols - 1) {
                let h0 = dem.data[r * dem.ncols + c];
                let h1 = dem.data[r * dem.ncols + c + 1];
                let h2 = dem.data[(r + 1) * dem.ncols + c + 1];
                let h3 = dem.data[(r + 1) * dem.ncols + c];
                let x0 = mx + c as f64 * cell_w;
                let y0 = my + r as f64 * cell_h;

                let mut pts = Vec::with_capacity(4);
                let edges = [
                    (h0, h1, (x0, y0), (x0 + cell_w, y0)),
                    (h1, h2, (x0 + cell_w, y0), (x0 + cell_w, y0 + cell_h)),
                    (h2, h3, (x0 + cell_w, y0 + cell_h), (x0, y0 + cell_h)),
                    (h3, h0, (x0, y0 + cell_h), (x0, y0)),
                ];
                for (va, vb, pa, pb) in edges {
                    if (va < iso && vb >= iso) || (vb < iso && va >= iso) {
                        let denom = (vb - va).abs().max(1e-6);
                        let frac = ((iso - va).abs() / denom).clamp(0.0, 1.0);
                        pts.push((pa.0 + (pb.0 - pa.0) * frac, pa.1 + (pb.1 - pa.1) * frac));
                    }
                }
                if pts.len() >= 2 {
                    let _ = writeln!(
                        out,
                        "<line x1=\"{:.1}\" y1=\"{:.1}\" x2=\"{:.1}\" y2=\"{:.1}\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>",
                        pts[0].0, pts[0].1, pts[1].0, pts[1].1
                    );
                }
            }
        }
    }

    let _ = writeln!(
        out,
        "<rect x=\"{mx:.1}\" y=\"{my:.1}\" width=\"{mw:.1}\" height=\"{mh:.1}\" fill=\"none\" stroke=\"#94b2d8\" stroke-width=\"1.5\"/>"
    );
    let hemi = if origin_utm.northern { 'N' } else { 'S' };
    out.push_str("<polygon points=\"705,95 693,132 705,122 717,132\" fill=\"#8ce8ff\"/>\n");
    out.push_str("<text x=\"700\" y=\"88\" fill=\"#e8f1ff\" font-family=\"monospace\" font-size=\"14\">N</text>\n");
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"172\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"11\">GRID: {}x{}</text>",
        dem.ncols, dem.nrows
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"192\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"11\">MIN: {min_h:.1} m</text>"
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"212\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"11\">MAX: {max_h:.1} m</text>"
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"232\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"11\">SLOPE: {mean_slope_deg:.1} deg</text>"
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"252\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"11\">UTM: Z{}{hemi}</text>",
        origin_utm.zone
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"272\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"10\">E:{:.0}m</text>",
        origin_utm.easting_m
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"290\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"10\">N:{:.0}m</text>",
        origin_utm.northing_m
    );
    let _ = writeln!(
        out,
        "<text x=\"644\" y=\"310\" fill=\"#8ce8ff\" font-family=\"monospace\" font-size=\"10\">WGS84: {:.3},{:.3}</text>",
        origin_wgs84.lat_deg, origin_wgs84.lon_deg
    );
    out.push_str(
        "<text x=\"644\" y=\"332\" fill=\"#94b2d8\" font-family=\"monospace\" font-size=\"10\">ENGINE: gis-core</text>\n",
    );
    out.push_str("<line x1=\"40\" y1=\"560\" x2=\"160\" y2=\"560\" stroke=\"#e8f1ff\" stroke-width=\"3\"/>\n");
    let _ = writeln!(
        out,
        "<text x=\"170\" y=\"564\" fill=\"#b8cce8\" font-family=\"monospace\" font-size=\"12\">SCALE 0 — {:.0} m (CRS UTM Z{}{hemi} / WGS84)</text>",
        dem.cellsize * 6.0,
        origin_utm.zone
    );
    out.push_str("</svg>\n");
    Ok(out)
}

/// Builds a `PlayableLevel` (`.bslevel`) backed by `gis_core::DemGrid` and WGS84/UTM provenance.
pub fn build_real_geo_level(
    geo: &mut GeoStudioState,
    doc: &mut LiveDocument,
) -> Result<PlayableLevel, String> {
    let res = execute_real_geo_deliverable(geo, doc)?;
    Ok(res.level)
}

/// Executes real `domains/geo/gis-core` DEM construction, WGS84<->UTM reprojection provenance,
/// `DemGrid::slope_aspect_rad` terrain analytics, `.bslevel` persistence, and marching-squares contour SVG.
pub fn execute_real_geo_deliverable(
    geo: &mut GeoStudioState,
    doc: &mut LiveDocument,
) -> Result<GeoPipelineResult, String> {
    let preset = geo.preset_name();
    let (dem, origin_wgs84, origin_utm, roundtrip_err_deg) = build_real_geo_dem_grid(geo)?;
    if roundtrip_err_deg > 1e-6 {
        return Err(format!(
            "gis-core WGS84<->UTM reprojection drift {roundtrip_err_deg:.3e} deg exceeded tolerance"
        ));
    }

    let mut slope_sum_rad = 0.0_f64;
    let mut slope_samples = 0usize;
    for r in 2..(dem.nrows - 2) {
        let wy = dem.yllcorner + (dem.nrows - 1 - r) as f64 * dem.cellsize + 0.5 * dem.cellsize;
        for c in 2..(dem.ncols - 2) {
            let wx = dem.xllcorner + c as f64 * dem.cellsize + 0.5 * dem.cellsize;
            if let Some((slope_rad, _aspect)) = dem.slope_aspect_rad(wx, wy) {
                slope_sum_rad += slope_rad;
                slope_samples += 1;
            }
        }
    }
    let mean_slope_deg = if slope_samples > 0 {
        (slope_sum_rad / slope_samples as f64).to_degrees()
    } else {
        0.0
    };

    let asc = dem.to_ascii_grid();
    let mut level = PlayableLevel::from_esri_ascii_dem(preset, &asc, 96.0, geo.elevation_scale)
        .map_err(|e| e.to_string())?;
    level.biome = geo.biome();
    let level_text = level.to_text().map_err(|e| e.to_string())?;

    let level_uri = format!("geo://levels/{preset}.bslevel");
    let mut lmeta = BTreeMap::new();
    lmeta.insert("preset".into(), preset.into());
    lmeta.insert("biome".into(), level.biome.as_str().into());
    lmeta.insert("engine".into(), "gis-core::DemGrid+proj".into());
    lmeta.insert("dims".into(), format!("{}x{}", dem.ncols, dem.nrows));
    lmeta.insert("utm_zone".into(), origin_utm.zone.to_string());
    lmeta.insert(
        "wgs84_origin".into(),
        format!("{:.6},{:.6}", origin_wgs84.lon_deg, origin_wgs84.lat_deg),
    );
    lmeta.insert(
        "utm_origin".into(),
        format!("{:.2},{:.2}", origin_utm.easting_m, origin_utm.northing_m),
    );
    doc.db
        .upsert(&level_uri, AssetKind::Scene, level_text.into_bytes(), lmeta);

    geo.loaded_dem_name = preset.to_string();
    geo.last_dem_dims = (dem.ncols, dem.nrows);

    let svg_text = render_dem_contour_svg_gis(
        &level.name,
        &dem,
        level.biome.as_str(),
        origin_wgs84,
        origin_utm,
        mean_slope_deg,
    )?;
    geo.last_svg_bytes = svg_text.len();

    let svg_uri = format!("geo://maps/{}.svg", level.name);
    let mut smeta = BTreeMap::new();
    smeta.insert("format".into(), "svg_topo_contours".into());
    smeta.insert("engine".into(), "gis-core::DemGrid+proj".into());
    smeta.insert("biome".into(), level.biome.as_str().into());
    smeta.insert("grid".into(), format!("{}x{}", dem.ncols, dem.nrows));
    smeta.insert("utm_zone".into(), origin_utm.zone.to_string());
    smeta.insert("mean_slope_deg".into(), format!("{mean_slope_deg:.3}"));
    doc.db
        .upsert(&svg_uri, AssetKind::Generic, svg_text.as_bytes().to_vec(), smeta);

    Ok(GeoPipelineResult {
        level,
        svg_uri,
        svg_text,
        utm_zone: origin_utm.zone,
        origin_utm,
        origin_wgs84,
        roundtrip_err_deg,
        mean_slope_deg,
    })
}

#[derive(Debug, Clone)]
pub struct AudioDspResult {
    pub wav_bytes: Vec<u8>,
    pub sample_rate: u32,
    pub channels: usize,
    pub total_frames: usize,
    pub peak: f32,
    pub graph_eval_order: Vec<NodeId>,
    pub scheduled_notes: usize,
}

fn encode_block_stereo_pcm16_wav(block: &Block) -> Vec<u8> {
    let channels = block.channels() as u16;
    let sample_rate = block.sample_rate();
    let samples = block.samples();
    let data_bytes = (samples.len().saturating_mul(2)) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let block_align = 2u16.saturating_mul(channels);
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));

    let mut buf = Vec::with_capacity(44 + samples.len() * 2);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let q = (clamped * f32::from(i16::MAX)).round() as i16;
        buf.extend_from_slice(&q.to_le_bytes());
    }
    buf
}

/// Synthesizes multi-track stereo audio using `domains/audio/audio-dsp` (`MidiNote` scheduling,
/// `MixerGraph` DAG routing, `GainEffect`, `BiquadEffect` EQ/LPF, `DelayEffect` echo, `NullSink`),
/// updates `AudioPatternState` metering, and publishes stereo PCM16 WAV to `AssetDb`.
pub fn execute_real_audio_dsp_wav(
    audio: &mut AudioPatternState,
    db: &mut AssetDb,
) -> Result<AudioDspResult, String> {
    let sample_rate: u32 = 22_050;
    let channels: usize = 2;
    let bpm_f32 = audio.bpm.clamp(40.0, 240.0);
    let bpm_u32 = bpm_f32.round() as u32;
    let step_secs = 60.0 / (bpm_f32 * 4.0);
    let frames_per_step = ((step_secs * sample_rate as f32).round() as usize).max(256);
    let total_frames = frames_per_step * 16;

    // 1. Schedule active step-sequencer hits as sample-accurate MIDI notes.
    let ppqn = 480u32;
    let bass_keys = [33u8, 36, 38, 40];
    let lead_keys = [69u8, 72, 74, 76];
    let mut notes = Vec::new();
    for step in 0..16 {
        let tick = (step as u64) * 120;
        for track in 0..4 {
            if audio.steps[track][step] && !audio.track_muted[track] {
                let key = match track {
                    0 => 36,
                    1 => 38,
                    2 => bass_keys[(step / 4) % bass_keys.len()],
                    _ => lead_keys[step % lead_keys.len()],
                };
                notes.push(MidiNote {
                    track: track as u32,
                    tick,
                    length: 110,
                    key,
                    velocity: 110,
                });
            }
        }
    }
    let scheduled =
        schedule_notes(&notes, ppqn, bpm_u32, sample_rate).map_err(|e| e.to_string())?;

    // 2. Render per-track stereo source blocks.
    let mut track_blocks = vec![
        Block::new(total_frames, channels, sample_rate).map_err(|e| e.to_string())?,
        Block::new(total_frames, channels, sample_rate).map_err(|e| e.to_string())?,
        Block::new(total_frames, channels, sample_rate).map_err(|e| e.to_string())?,
        Block::new(total_frames, channels, sample_rate).map_err(|e| e.to_string())?,
    ];
    for ev in &scheduled {
        let track = ev.track as usize;
        if track >= 4 {
            continue;
        }
        let start = (ev.start_sample as usize).min(total_frames);
        let end = (ev.end_sample as usize).max(start + frames_per_step).min(total_frames);
        let freq_hz = 440.0_f64 * 2.0_f64.powf((f64::from(ev.key) - 69.0) / 12.0);
        let (pan_l, pan_r) = match track {
            0 | 2 => (0.75_f32, 0.75_f32),
            1 => (0.88_f32, 0.52_f32),
            _ => (0.52_f32, 0.88_f32),
        };
        let out = track_blocks[track].samples_mut();
        for f in start..end {
            let local = f - start;
            let t = local as f64 / f64::from(sample_rate);
            let mono = match track {
                0 => {
                    let env = (-t * 22.0).exp();
                    let sweep = 48.0 + 120.0 * (-t * 36.0).exp();
                    ((TAU * sweep * t).sin() * env * 0.55) as f32
                }
                1 => {
                    let env = (-t * 28.0).exp();
                    let noise = ((local as u32)
                        .wrapping_mul(1664525)
                        .wrapping_add(1013904223)
                        >> 16) as f32
                        / 32768.0
                        - 1.0;
                    let body = (TAU * 190.0 * t).sin() as f32;
                    (noise * 0.65 + body * 0.35) * env as f32 * 0.40
                }
                2 => {
                    let env = (-t * 9.0).exp();
                    ((TAU * freq_hz * t).sin() * env * 0.35) as f32
                }
                _ => {
                    let env = (-t * 11.0).exp();
                    let tone =
                        (TAU * freq_hz * t).sin() + 0.25 * (TAU * freq_hz * 2.0 * t).sin();
                    (tone * env * 0.28) as f32
                }
            };
            out[f * 2] += mono * pan_l;
            out[f * 2 + 1] += mono * pan_r;
        }
    }

    // 3. Build real MixerGraph (4 tracks -> drums_bus + synth_bus + echo_bus -> master).
    let mut graph = MixerGraph::new();
    let n_kck = graph.add_node("kick", NodeKind::Track(0)).map_err(|e| e.to_string())?;
    let n_snr = graph.add_node("snare", NodeKind::Track(1)).map_err(|e| e.to_string())?;
    let n_bas = graph.add_node("bass", NodeKind::Track(2)).map_err(|e| e.to_string())?;
    let n_led = graph.add_node("lead", NodeKind::Track(3)).map_err(|e| e.to_string())?;
    let n_drums = graph.add_node("drums_bus", NodeKind::Bus(0)).map_err(|e| e.to_string())?;
    let n_synth = graph.add_node("synth_bus", NodeKind::Bus(1)).map_err(|e| e.to_string())?;
    let n_echo = graph.add_node("lead_echo", NodeKind::Bus(2)).map_err(|e| e.to_string())?;
    let n_echo_gain = graph
        .add_node("lead_echo_trim", NodeKind::Bus(3))
        .map_err(|e| e.to_string())?;
    let n_master = graph.add_node("master", NodeKind::Master).map_err(|e| e.to_string())?;

    graph.add_edge(n_kck, n_drums).map_err(|e| e.to_string())?;
    graph.add_edge(n_snr, n_drums).map_err(|e| e.to_string())?;
    graph.add_edge(n_bas, n_synth).map_err(|e| e.to_string())?;
    graph.add_edge(n_led, n_synth).map_err(|e| e.to_string())?;
    graph.add_edge(n_led, n_echo).map_err(|e| e.to_string())?;
    graph.add_edge(n_echo, n_echo_gain).map_err(|e| e.to_string())?;
    graph.add_edge(n_drums, n_master).map_err(|e| e.to_string())?;
    graph.add_edge(n_synth, n_master).map_err(|e| e.to_string())?;
    graph.add_edge(n_echo_gain, n_master).map_err(|e| e.to_string())?;

    let mut processors: Vec<Option<Box<dyn Processor>>> =
        (0..graph.node_count()).map(|_| None).collect();
    for (idx, nid) in [n_kck, n_snr, n_bas, n_led].into_iter().enumerate() {
        let gain = if audio.track_muted[idx] {
            0.0
        } else {
            audio.track_gain[idx].clamp(0.0, 1.5)
        };
        let mut fx = GainEffect::new(gain).map_err(|e| e.to_string())?;
        fx.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
        processors[nid] = Some(Box::new(fx));
    }

    let mut drums_eq = BiquadEffect::new(5200.0, 0.707).map_err(|e| e.to_string())?;
    drums_eq.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
    processors[n_drums] = Some(Box::new(drums_eq));

    let mut synth_eq = BiquadEffect::new(4400.0, 0.85).map_err(|e| e.to_string())?;
    synth_eq.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
    processors[n_synth] = Some(Box::new(synth_eq));

    let mut echo_delay = DelayEffect::with_channels((sample_rate as usize / 18).max(64), channels);
    echo_delay.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
    processors[n_echo] = Some(Box::new(echo_delay));

    let mut echo_trim = GainEffect::new(0.22).map_err(|e| e.to_string())?;
    echo_trim.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
    processors[n_echo_gain] = Some(Box::new(echo_trim));

    match audio.master_fx {
        AudioMasterFx::Clean => {
            let mut g = GainEffect::new(0.95).map_err(|e| e.to_string())?;
            g.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
            processors[n_master] = Some(Box::new(g));
        }
        AudioMasterFx::WarmDrive => {
            let mut g = GainEffect::new(1.15).map_err(|e| e.to_string())?;
            g.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
            processors[n_master] = Some(Box::new(g));
        }
        AudioMasterFx::LowPass => {
            let mut lpf = BiquadEffect::new(900.0, 0.707).map_err(|e| e.to_string())?;
            lpf.prepare(sample_rate, total_frames).map_err(|e| e.to_string())?;
            processors[n_master] = Some(Box::new(lpf));
        }
    }

    let mut master_out = Block::new(total_frames, channels, sample_rate).map_err(|e| e.to_string())?;
    let track_inputs = [
        (n_kck, &track_blocks[0]),
        (n_snr, &track_blocks[1]),
        (n_bas, &track_blocks[2]),
        (n_led, &track_blocks[3]),
    ];
    let eval_order = graph
        .evaluate(&track_inputs, &mut processors, &mut master_out)
        .map_err(|e| e.to_string())?;

    if audio.master_fx == AudioMasterFx::WarmDrive {
        let norm = 2.2_f32.tanh();
        for s in master_out.samples_mut() {
            *s = ((*s * 2.2).tanh() / norm).clamp(-1.0, 1.0);
        }
    } else {
        for s in master_out.samples_mut() {
            *s = s.clamp(-0.98, 0.98);
        }
    }

    let mut sink = NullSink::new(sample_rate, total_frames).map_err(|e| e.to_string())?;
    sink.write_block(&master_out).map_err(|e| e.to_string())?;

    let mut peak = 0.0_f32;
    let mut bands = [0.0_f32; 8];
    let samples = master_out.samples();
    let band_chunk = (samples.len() / 8).max(1);
    for (idx, &v) in samples.iter().enumerate() {
        let av = v.abs();
        if av > peak {
            peak = av;
        }
        let b = (idx / band_chunk).min(7);
        if av > bands[b] {
            bands[b] = av;
        }
    }

    let wav_bytes = encode_block_stereo_pcm16_wav(&master_out);
    audio.last_wav_bytes = wav_bytes.len();
    audio.last_peak = peak;
    audio.spectrum_bands = bands;

    let mut meta = BTreeMap::new();
    meta.insert("format".into(), "wav_pcm16_stereo".into());
    meta.insert(
        "engine".into(),
        "audio-dsp::MixerGraph+BiquadEffect+DelayEffect".into(),
    );
    meta.insert("sample_rate".into(), sample_rate.to_string());
    meta.insert("channels".into(), channels.to_string());
    meta.insert("bpm".into(), format!("{bpm_f32:.1}"));
    meta.insert("graph_nodes".into(), graph.node_count().to_string());
    meta.insert("midi_events".into(), scheduled.len().to_string());
    meta.insert("bytes".into(), wav_bytes.len().to_string());

    db.upsert(
        "audio://masters/track_01_master.wav",
        AssetKind::Audio,
        wav_bytes.clone(),
        meta.clone(),
    );
    db.upsert(
        "audio://studio/pattern_stereo.wav",
        AssetKind::Audio,
        wav_bytes.clone(),
        meta,
    );

    Ok(AudioDspResult {
        wav_bytes,
        sample_rate,
        channels,
        total_frames,
        peak,
        graph_eval_order: eval_order,
        scheduled_notes: scheduled.len(),
    })
}

#[derive(Debug, Clone)]
pub struct RigidBodySimOutcome {
    pub steps: usize,
    pub initial_y_m: f64,
    pub final_y_m: f64,
    pub final_vy_m_s: f64,
    pub mass_kg: f64,
}

/// Steps a real `rigid_body::World` under Y-up gravity with a static ground box and dynamic CAD body
/// using `RigidBackend::BuiltinPgs`.
pub fn execute_real_rigid_body_sim(
    desc: &GameRigidBodyDesc,
    initial_height_m: f64,
    steps: usize,
    dt_s: f64,
) -> Result<RigidBodySimOutcome, String> {
    execute_real_rigid_body_sim_with_backend(
        desc,
        initial_height_m,
        steps,
        dt_s,
        RigidBackend::BuiltinPgs,
    )
}

/// Steps a real `rigid_body::World` under Y-up gravity using a selectable [`RigidBackend`]
/// (`BuiltinPgs` or `Rapier3d`).
pub fn execute_real_rigid_body_sim_with_backend(
    desc: &GameRigidBodyDesc,
    initial_height_m: f64,
    steps: usize,
    dt_s: f64,
    backend: RigidBackend,
) -> Result<RigidBodySimOutcome, String> {
    let grav = UpAxis::YUp.gravity_m_s2();
    let mut world = PhysicsWorld::with_backend(
        default_rigid_settings()?,
        RbVec3::new(grav[0], grav[1], grav[2]),
        backend,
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

/// Steps an opt-in `soft_body::NedoSoftBodyBackend` cloth simulation frame without altering
/// `SoftBodyConfig::default()` or `SoftBodyConfig::pure_xpbd_profile()`.
pub fn execute_real_soft_body_nedo(
    nx: usize,
    ny: usize,
    mode: NedoExecMode,
) -> Result<NedoSoftBodyReport, String> {
    let problem = NedoSoftBodyProblem::cloth_grid(
        nx,
        ny,
        1.0,
        1.0,
        1.2,
        1.0,
        ClothMatParams::default(),
        0.5,
        true,
    );
    let cfg = NedoSoftBodyConfig::default();
    let mut backend =
        NedoSoftBodyBackend::new(problem, cfg, mode).map_err(|e| e.to_string())?;
    backend.step_frame().map_err(|e| e.to_string())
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

    /// Returns the canonical `v1` capability registry with all Stage 6 backend descriptors.
    pub fn capabilities(&self) -> CapabilityRegistry {
        CapabilityRegistry::v1_default()
    }

    /// Resolves a registered backend descriptor by capability ID and optional backend ID
    /// (falling back to the capability's default backend when `requested_backend` is `None`).
    pub fn resolve_backend(
        &self,
        registry: &CapabilityRegistry,
        capability_id: &str,
        requested_backend: Option<&str>,
    ) -> Result<BackendDescriptor, AgentError> {
        match requested_backend {
            Some(bid) => registry
                .find_backend(capability_id, bid)
                .cloned()
                .ok_or_else(|| {
                    AgentError::UnsupportedCapability(format!(
                        "backend '{bid}' not registered for capability '{capability_id}'"
                    ))
                }),
            None => registry
                .default_backend(capability_id)
                .cloned()
                .ok_or_else(|| {
                    AgentError::UnsupportedCapability(format!(
                        "capability '{capability_id}' has no registered default backend"
                    ))
                }),
        }
    }

    /// Dispatches a Stage 6 backend invocation directly through Desktop Studio's unified
    /// capability interface without constructing an external JSON request.
    pub fn dispatch_backend(
        &self,
        session: &mut AgentSession,
        capability_id: impl Into<String>,
        backend_id: Option<&str>,
        action: impl Into<String>,
        params: BTreeMap<String, JsonValue>,
    ) -> Result<BackendExecutionReport, AgentError> {
        let req = AgentRequest::new(
            "studio-dispatch",
            AgentOperation::InvokeBackend {
                capability_id: capability_id.into(),
                backend_id: backend_id.map(str::to_string),
                action: action.into(),
                params,
            },
        );
        session.preflight_request(&req)?;
        match req.operation {
            AgentOperation::InvokeBackend {
                capability_id,
                backend_id,
                action,
                params,
            } => match self.execute_real_backend(
                session,
                false,
                capability_id,
                backend_id,
                action,
                params,
            )? {
                ResponsePayload::BackendCompleted(rep) => Ok(rep),
                other => Err(AgentError::ValidationFailed(format!(
                    "unexpected payload from InvokeBackend: {other:?}"
                ))),
            },
            _ => unreachable!(),
        }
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
            AgentOperation::InvokeBackend {
                capability_id,
                backend_id,
                action,
                params,
            } => match self.execute_real_backend(
                session,
                dry_run,
                capability_id,
                backend_id,
                action,
                params,
            ) {
                Ok(payload) => AgentResponse::ok(req_id, payload),
                Err(err) => AgentResponse::err(req_id, &err),
            },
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

    fn execute_real_backend(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        capability_id: String,
        requested_backend: Option<String>,
        action: String,
        params: BTreeMap<String, JsonValue>,
    ) -> Result<ResponsePayload, AgentError> {
        let reg = self.capabilities();
        let backend = self.resolve_backend(&reg, &capability_id, requested_backend.as_deref())?;
        let mut metrics = BTreeMap::new();
        let mut details = BTreeMap::new();
        let mut output_uri: Option<String> = None;

        match (capability_id.as_str(), backend.id.as_str()) {
            ("numerics.compute", "faer") => {
                reject_unknown_params(&params, &["size"])?;
                let n = param_usize(&params, "size", 6)?.clamp(2, 64);
                let mut a = DMatrix::zeros(n, n);
                let mut b_vec = Vec::with_capacity(n);
                let mut triplets = Vec::new();
                for i in 0..n {
                    a[(i, i)] = 4.0;
                    triplets.push((i, i, 4.0));
                    if i + 1 < n {
                        a[(i, i + 1)] = -1.0;
                        a[(i + 1, i)] = -1.0;
                        triplets.push((i, i + 1, -1.0));
                        triplets.push((i + 1, i, -1.0));
                    }
                    b_vec.push((i + 1) as f64);
                }
                let rhs = DVector::from_vec(b_vec);
                let x_chol = a
                    .solve_cholesky_faer(&rhs)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let x_lu = a
                    .solve_lu_faer(&rhs)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let csr = NumCsrMatrix::from_triplets(n, n, &triplets)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let x_sparse = csr
                    .cholesky_solve_faer(&rhs)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let ax = csr
                    .mul_vec(&x_sparse)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let mut res_sq = 0.0;
                let mut max_diff = 0.0_f64;
                for i in 0..n {
                    let r = ax.data[i] - rhs.data[i];
                    res_sq += r * r;
                    max_diff = max_diff
                        .max((x_chol.data[i] - x_sparse.data[i]).abs())
                        .max((x_lu.data[i] - x_sparse.data[i]).abs());
                }
                metrics.insert("dim".into(), n as f64);
                metrics.insert("sparse_residual_l2".into(), res_sq.sqrt());
                metrics.insert("dense_sparse_max_diff".into(), max_diff);
                details.insert("solvers".into(), "faer::{cholesky,lu,sparse_llt}".into());
            }
            ("numerics.compute", "rustfft") => {
                reject_unknown_params(&params, &["size"])?;
                let n = param_usize(&params, "size", 96)?.clamp(2, 16384);
                let plan = FftPlan::new(n)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let input: Vec<NumComplex> = (0..n)
                    .map(|k| {
                        let t = TAU * 3.0 * (k as f64) / (n as f64);
                        NumComplex::new(t.cos() + 0.5 * (2.0 * t).sin(), 0.0)
                    })
                    .collect();
                let spectrum = plan
                    .forward(&input)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let recovered = plan
                    .inverse(&spectrum)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let max_err = input
                    .iter()
                    .zip(&recovered)
                    .map(|(a, b)| ((a.re - b.re).powi(2) + (a.im - b.im).powi(2)).sqrt())
                    .fold(0.0_f64, f64::max);
                let peak_bin = spectrum
                    .iter()
                    .take(n / 2 + 1)
                    .enumerate()
                    .max_by(|(_, a), (_, b)| a.norm().total_cmp(&b.norm()))
                    .map_or(0, |(idx, _)| idx);
                metrics.insert("fft_len".into(), n as f64);
                metrics.insert("roundtrip_max_err".into(), max_err);
                metrics.insert("peak_bin".into(), peak_bin as f64);
                details.insert("plan".into(), "rustfft::FftPlan".into());
            }
            ("numerics.compute", "nedo_fairing") => {
                reject_unknown_params(&params, &["size", "iters", "stiff_ratio"])?;
                let grid = param_usize(&params, "size", 8)?.clamp(4, 24);
                let iters = param_usize(&params, "iters", 60)?.clamp(5, 300);
                let stiff_ratio = param_f64(&params, "stiff_ratio", 10.0)?.clamp(1.0, 1000.0) as f32;
                let prob = MeshFairingProblem::perturbed_patch(grid, grid, 1.0, 1.0, stiff_ratio)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let cmp = compare_fairing_solvers(&prob, iters, NedoConfig::default())
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                metrics.insert("initial_energy".into(), f64::from(cmp.initial_energy));
                metrics.insert("nedo_energy".into(), f64::from(cmp.nedo_energy));
                metrics.insert("cg_energy".into(), f64::from(cmp.cg_energy));
                metrics.insert("gd_energy".into(), f64::from(cmp.gd_energy));
                metrics.insert("nedo_grad_rms".into(), f64::from(cmp.nedo_grad_rms));
                metrics.insert("cg_grad_rms".into(), f64::from(cmp.cg_grad_rms));
                details.insert("pilot".into(), "numerics::nedo::MeshFairingProblem".into());
            }
            ("asset_db.query", "rkyv_lz4") => {
                reject_unknown_params(&params, &["nodes", "output_uri"])?;
                let n_nodes = param_usize(&params, "nodes", 16)?.clamp(3, 1024);
                let mut edges = Vec::with_capacity(n_nodes);
                for i in 0..(n_nodes - 1) {
                    edges.push((i as u32, (i + 1) as u32));
                }
                let csr = PackedCsrGraph::from_dense_dag_edges(n_nodes as u32, &edges);
                let bytes = csr
                    .to_rkyv_lz4_bytes()
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let validated =
                    PackedCsrGraph::access_rkyv_lz4(&bytes, DEFAULT_MAX_DECOMPRESSED_BYTES)
                        .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let archived = validated
                    .archived()
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let roundtrip =
                    PackedCsrGraph::from_rkyv_lz4_bytes(&bytes, DEFAULT_MAX_DECOMPRESSED_BYTES)
                        .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let snap: PackedCsrGraphSnapshot = roundtrip.to_snapshot();
                let reencoded = encode_rkyv_lz4(&snap)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let decoded_snap: PackedCsrGraphSnapshot = decode_rkyv_lz4(&reencoded)
                    .and_then(|a| a.deserialize())
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let sha = sha256_hex(&bytes);
                let uri = param_str(&params, "output_uri", "assetdb://snapshots/graph.bsdc")?;
                if !dry_run {
                    let mut meta = BTreeMap::new();
                    meta.insert("format".into(), "bsdc-rkyv-lz4".into());
                    meta.insert("sha256".into(), sha.clone());
                    session.doc.db.upsert(uri, AssetKind::Generic, bytes.clone(), meta);
                }
                output_uri = Some(uri.to_string());
                metrics.insert("node_count".into(), roundtrip.node_count() as f64);
                metrics.insert("edge_count".into(), roundtrip.edge_count() as f64);
                metrics.insert("archived_nodes".into(), archived.idx_to_id.len() as f64);
                metrics.insert("compressed_bytes".into(), bytes.len() as f64);
                metrics.insert("uncompressed_bytes".into(), validated.uncompressed_len() as f64);
                metrics.insert(
                    "snapshot_node_match".into(),
                    if decoded_snap.idx_to_id.len() == n_nodes { 1.0 } else { 0.0 },
                );
                details.insert("sha256".into(), sha);
                details.insert("codec".into(), "asset_db::codec::bsdc-rkyv-lz4".into());
            }
            ("asset_db.query", "bsdb_v1") => {
                reject_unknown_params(&params, &[])?;
                let count = session.doc.db.records().count();
                metrics.insert("asset_count".into(), count as f64);
                details.insert("store".into(), "asset_db::AssetDb".into());
            }
            ("geometry.mesh_ops", "parry3d") => {
                reject_unknown_params(&params, &[])?;
                let src = SourceMesh::parametric_solid(
                    ParametricSolidKind::ChamferedBlock,
                    [0.4, 0.3, 0.2],
                    0.02,
                    4,
                )
                .map_err(AgentError::ValidationFailed)?;
                let tris: Vec<[u32; 3]> = src
                    .indices
                    .iter()
                    .map(|&[a, b, c]| [a as u32, b as u32, c as u32])
                    .collect();
                let query = SpatialMeshQuery::from_triangles_f32(&src.positions, &tris, false)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let proj = query.project_point(MkVec3::new(0.8, 0.0, 0.0), false);
                let ray_hit = query.cast_ray(
                    MkVec3::new(2.0, 0.0, 0.0),
                    MkVec3::new(-1.0, 0.0, 0.0),
                    10.0,
                    false,
                    RayCulling::TwoSided,
                );
                let contact = query.contact_with_sphere(MkVec3::new(0.2, 0.0, 0.0), 0.12, 0.5);
                metrics.insert("triangle_count".into(), query.triangle_count() as f64);
                metrics.insert("proj_distance".into(), proj.distance);
                metrics.insert("ray_hit".into(), if ray_hit.is_some() { 1.0 } else { 0.0 });
                metrics.insert(
                    "ray_toi".into(),
                    ray_hit.map_or(-1.0, |h| h.time_of_impact),
                );
                metrics.insert(
                    "contact_found".into(),
                    if contact.is_some() { 1.0 } else { 0.0 },
                );
                details.insert("engine".into(), "parry3d::shape::TriMesh+Bvh".into());
            }
            ("geometry.mesh_ops", "robust") => {
                reject_unknown_params(&params, &[])?;
                let o2 = orient2d([0.0, 0.0], [1.0, 0.0], [0.0, 1.0])
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let o3 = orient3d(
                    [0.0, 0.0, 0.0],
                    [1.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0],
                    [0.0, 0.0, 1.0],
                )
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let ic = incircle([0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [0.25, 0.25])
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let is = insphere(
                    [0.0, 0.0, 0.0],
                    [1.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0],
                    [0.0, 0.0, 1.0],
                    [0.1, 0.1, 0.1],
                )
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let pit = point_in_tetrahedron(
                    [0.1, 0.1, 0.1],
                    [0.0, 0.0, 0.0],
                    [1.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0],
                    [0.0, 0.0, 1.0],
                )
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                metrics.insert("orient2d".into(), f64::from(o2));
                metrics.insert("orient3d".into(), f64::from(o3));
                metrics.insert("incircle".into(), f64::from(ic));
                metrics.insert("insphere".into(), f64::from(is));
                metrics.insert("point_in_tet".into(), f64::from(pit));
                details.insert("engine".into(), "robust::Shewchuk".into());
            }
            ("geometry.mesh_ops", "meshopt") => {
                reject_unknown_params(&params, &[])?;
                let src = SourceMesh::parametric_solid(
                    ParametricSolidKind::FilletedBracket,
                    [0.24, 0.14, 0.08],
                    0.012,
                    8,
                )
                .map_err(AgentError::ValidationFailed)?;
                let tris: Vec<[u32; 3]> = src
                    .indices
                    .iter()
                    .map(|&[a, b, c]| [a as u32, b as u32, c as u32])
                    .collect();
                let before = analyze_acmr(&tris, src.positions.len());
                let (opt_pos, _opt_norm, _opt_col, opt_tris) =
                    optimize_mesh_pipeline(&src.positions, &src.normals, &src.colors, &tris);
                let after = analyze_acmr(&opt_tris, opt_pos.len());
                let target_tris = (opt_tris.len() / 2).max(4);
                let simplified = simplify_qem(&opt_pos, &opt_tris, target_tris, 0.05, true);
                let meshlets = build_meshlets(&opt_pos, &opt_tris, 64, 124, 0.5);
                metrics.insert("source_tris".into(), tris.len() as f64);
                metrics.insert("acmr_before".into(), f64::from(before.acmr));
                metrics.insert("acmr_after".into(), f64::from(after.acmr));
                metrics.insert("simplified_tris".into(), simplified.indices.len() as f64);
                metrics.insert("simplify_rel_err".into(), f64::from(simplified.relative_error));
                metrics.insert("meshlet_count".into(), meshlets.descriptors.len() as f64);
                details.insert("engine".into(), "meshopt 0.7.0".into());
            }
            ("rendering.invoke_headless", backend_id @ ("embree4" | "studio_bvh" | "bvh_reference")) => {
                reject_unknown_params(
                    &params,
                    &["width", "height", "samples_per_pixel", "seed", "output_uri"],
                )?;
                let width = param_usize(&params, "width", 24)?.clamp(4, 512) as u32;
                let height = param_usize(&params, "height", 24)?.clamp(4, 512) as u32;
                let spp = param_usize(&params, "samples_per_pixel", 2)?.clamp(1, 64) as u32;
                let seed_u64 = param_u64(&params, "seed", 42)?;
                let seed = u32::try_from(seed_u64).map_err(|_| {
                    AgentError::ValidationFailed(format!("parameter 'seed' out of u32 range: {seed_u64}"))
                })?;
                let out_uri = param_str(&params, "output_uri", "renders/stage6_cpu_rt.hdr")?;

                if backend_id == "bvh_reference" {
                    let scene = build_agent_pt_scene(session)
                        .map_err(|e| AgentError::ValidationFailed(e))?;
                    let out = render_candidate(
                        &scene,
                        RenderParams {
                            width,
                            height,
                            spp,
                            max_depth: 4,
                            seed: u64::from(seed),
                            allow_indirect: true,
                        },
                    );
                    let hdr = encode_hdr_frame(width, height, &pack_vec3_rgba32f(&out.radiance));
                    let sha = sha256_hex(&hdr);
                    if !dry_run {
                        session.doc.db.upsert(out_uri, AssetKind::Texture, hdr, BTreeMap::new());
                    }
                    output_uri = Some(out_uri.to_string());
                    metrics.insert("width".into(), f64::from(width));
                    metrics.insert("height".into(), f64::from(height));
                    details.insert("active_backend".into(), "BvhReference".into());
                    details.insert("sha256".into(), sha);
                } else {
                    let requested = if backend_id == "embree4" {
                        CpuRtBackend::Embree4
                    } else {
                        CpuRtBackend::BuiltinBvh
                    };
                    let (rt_scene, cam, env) = build_agent_rt_scene(session);
                    let accel = build_cpu_rt_accel(&rt_scene, requested)
                        .map_err(|e| AgentError::UnsupportedCapability(e.to_string()))?;
                    let mut opts = RtRenderOptions::default();
                    opts.params = RtRenderParams {
                        width,
                        height,
                        samples_per_dispatch: spp,
                        max_bounces: 4,
                        base_seed: seed,
                        readback_hdr: true,
                        ..RtRenderParams::default()
                    };
                    opts.output_aovs = true;
                    opts.readback_display = true;
                    let rt_out = cpu_trace_with_accel(
                        &rt_scene,
                        accel.as_ref(),
                        &cam,
                        &env,
                        None,
                        None,
                        &opts,
                    )
                    .map_err(AgentError::ValidationFailed)?;
                    let hdr_flat: Vec<f32> = rt_out
                        .hdr_rgba32f
                        .as_deref()
                        .unwrap_or(&[])
                        .iter()
                        .flat_map(|px| px.iter().copied())
                        .collect();
                    let encoded = encode_hdr_frame(width, height, &hdr_flat);
                    let sha = sha256_hex(&encoded);
                    if !dry_run {
                        let mut meta = BTreeMap::new();
                        meta.insert("engine".into(), accel.backend_label().to_string());
                        meta.insert("sha256".into(), sha.clone());
                        session.doc.db.upsert(out_uri, AssetKind::Texture, encoded, meta);
                    }
                    output_uri = Some(out_uri.to_string());
                    metrics.insert("width".into(), f64::from(width));
                    metrics.insert("height".into(), f64::from(height));
                    metrics.insert("total_rays".into(), rt_out.total_rays as f64);
                    metrics.insert("build_ms".into(), accel.build_ms());
                    metrics.insert("wall_ms".into(), rt_out.wall_ms);
                    metrics.insert("triangle_count".into(), accel.triangle_count() as f64);
                    details.insert("active_backend".into(), accel.backend_label().to_string());
                    details.insert("sha256".into(), sha);
                }
            }
            ("code_intel.analyze", "tree_sitter_cst") => {
                reject_unknown_params(&params, &["language", "source", "apply_incremental_edit"])?;
                let lang_str = param_str(&params, "language", "rust")?;
                let lang = match lang_str.to_ascii_lowercase().as_str() {
                    "rust" | "rs" => SyntaxLanguage::Rust,
                    "python" | "py" => SyntaxLanguage::Python,
                    "json" => SyntaxLanguage::Json,
                    other => {
                        return Err(AgentError::ValidationFailed(format!(
                            "parameter 'language' has unsupported value '{other}'"
                        )));
                    }
                };
                let default_src = "pub fn compute_sum(a: i32, b: i32) -> i32 {\n    let s = a + b;\n    s\n}\n";
                let src = param_str(&params, "source", default_src)?;
                let mut buf = TextBuffer::from_str(src);
                let mut cst = CstDocument::new(lang)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                cst.parse_full(&buf)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                if param_bool(&params, "apply_incremental_edit", false)? && buf.len_bytes() >= 1 {
                    let end = buf.len_bytes();
                    let _ = cst.apply_edit_and_replace(&mut buf, end..end, "\n// edited\n");
                }
                let folds = cst.fold_ranges();
                let errors = cst.collect_errors(16);
                let root_kind = cst
                    .tree()
                    .map_or("none", |t| t.root_node().kind())
                    .to_string();
                metrics.insert("fold_count".into(), folds.len() as f64);
                metrics.insert("error_count".into(), errors.len() as f64);
                metrics.insert("has_errors".into(), if cst.has_errors() { 1.0 } else { 0.0 });
                details.insert("language".into(), lang.as_str().to_string());
                details.insert("root_kind".into(), root_kind);
            }
            ("code_intel.analyze", "tree_sitter_index") => {
                reject_unknown_params(&params, &["source"])?;
                let default_src = "pub fn entry_point() -> i32 { helper_fn() }\nfn helper_fn() -> i32 { 42 }\nfn dead_fn() -> i32 { 0 }\n";
                let src = param_str(&params, "source", default_src)?;
                let idx = SemanticIndex::build(&[("src/lib.rs", src, Lang::Rust)]);
                let dead = idx.dead_functions();
                metrics.insert("definition_count".into(), idx.definitions.len() as f64);
                metrics.insert("reference_count".into(), idx.references.len() as f64);
                metrics.insert("call_edge_sources".into(), idx.call_edges.len() as f64);
                metrics.insert("dead_fn_count".into(), dead.len() as f64);
                details.insert("indexer".into(), "semantic_index::cst_index".into());
            }
            ("nodegraph.execute_wasm", "wasmi_sandbox") => {
                reject_unknown_params(
                    &params,
                    &["a", "b", "export_name", "max_fuel", "max_memory_bytes", "wasm_hex"],
                )?;
                let a = param_f64(&params, "a", 3.5)?;
                let b = param_f64(&params, "b", 1.25)?;
                let export_name = param_str(&params, "export_name", "eval")?;
                let max_fuel = param_u64(&params, "max_fuel", 100_000)?;
                if max_fuel == 0 || max_fuel > MAX_WASM_FUEL_CEILING {
                    return Err(AgentError::ValidationFailed(format!(
                        "parameter 'max_fuel' must be in 1..={MAX_WASM_FUEL_CEILING}, got {max_fuel}"
                    )));
                }
                let max_memory_bytes =
                    param_usize(&params, "max_memory_bytes", MAX_WASM_MEMORY_BYTES)?;
                if max_memory_bytes == 0 || max_memory_bytes > MAX_WASM_MEMORY_BYTES {
                    return Err(AgentError::ValidationFailed(format!(
                        "parameter 'max_memory_bytes' must be in 1..={MAX_WASM_MEMORY_BYTES}, got {max_memory_bytes}"
                    )));
                }
                let wasm_bytes = match params.get("wasm_hex") {
                    Some(v) => {
                        let hex = v.as_str().map_err(|_| {
                            AgentError::ValidationFailed(
                                "parameter 'wasm_hex' must be a hex string".to_string(),
                            )
                        })?;
                        let clean = hex.trim();
                        if clean.len() > MAX_WASM_PAYLOAD_BYTES * 2 {
                            return Err(AgentError::ValidationFailed(format!(
                                "WASM payload exceeds MAX_WASM_PAYLOAD_BYTES ({MAX_WASM_PAYLOAD_BYTES} bytes)"
                            )));
                        }
                        let decoded = decode_hex_bytes(clean)?;
                        if decoded.len() > MAX_WASM_PAYLOAD_BYTES {
                            return Err(AgentError::ValidationFailed(format!(
                                "WASM payload ({} bytes) exceeds MAX_WASM_PAYLOAD_BYTES ({MAX_WASM_PAYLOAD_BYTES} bytes)",
                                decoded.len()
                            )));
                        }
                        decoded
                    }
                    None => DEFAULT_EVAL_WASM.to_vec(),
                };
                let sandbox = WasmiSandbox::new();
                let outputs = sandbox
                    .eval_node(
                        &wasm_bytes,
                        export_name,
                        &[NgValue::F64(a), NgValue::F64(b)],
                        &[NgValueType::F64],
                        WasmLimits {
                            max_fuel,
                            max_memory_bytes,
                        },
                    )
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                let out_val = match outputs.first() {
                    Some(NgValue::F64(v)) => *v,
                    other => {
                        return Err(AgentError::ValidationFailed(format!(
                            "unexpected wasmi output: {other:?}"
                        )));
                    }
                };
                metrics.insert("result_f64".into(), out_val);
                metrics.insert("fuel_limit".into(), max_fuel as f64);
                details.insert("sandbox".into(), sandbox.backend_name().to_string());
                details.insert("export".into(), export_name.to_string());
            }
            ("physics.rigid_body", backend_id @ ("rapier3d" | "builtin_pgs")) => {
                reject_unknown_params(&params, &["steps", "dt_s", "drop_height_m"])?;
                let steps = param_usize(&params, "steps", 20)?.clamp(1, 5000);
                let dt_s = param_f64(&params, "dt_s", 1.0 / 60.0)?;
                if dt_s <= 0.0 {
                    return Err(AgentError::ValidationFailed(
                        "parameter 'dt_s' must be > 0".to_string(),
                    ));
                }
                let dt_s = dt_s.clamp(1e-5, 0.1);
                let drop_height_m = param_f64(&params, "drop_height_m", 1.5)?;
                let rb_backend = if backend_id == "rapier3d" {
                    RigidBackend::Rapier3d
                } else {
                    RigidBackend::BuiltinPgs
                };
                let body = GameRigidBodyDesc {
                    part_id: "stage6_box".into(),
                    source_asset: AssetId(0),
                    unit: LengthUnit::Meters,
                    up_axis: UpAxis::YUp,
                    mass_kg: 12.0,
                    center_of_mass: [0.0, 0.0, 0.0],
                    half_extents_m: [0.25, 0.25, 0.25],
                    inertia_diag: [0.5, 0.5, 0.5],
                    inertia_off_diag: [0.0, 0.0, 0.0],
                    friction_coeff: 0.6,
                    restitution_coeff: 0.2,
                    yield_strength_pa: 2.5e8,
                    fem_safety_factor: None,
                    mesh_triangles: 12,
                };
                let outcome = execute_real_rigid_body_sim_with_backend(
                    &body,
                    drop_height_m,
                    steps,
                    dt_s,
                    rb_backend,
                )
                .map_err(AgentError::ValidationFailed)?;
                metrics.insert("steps".into(), outcome.steps as f64);
                metrics.insert("initial_y_m".into(), outcome.initial_y_m);
                metrics.insert("final_y_m".into(), outcome.final_y_m);
                metrics.insert("final_vy_m_s".into(), outcome.final_vy_m_s);
                metrics.insert("mass_kg".into(), outcome.mass_kg);
                details.insert("solver".into(), format!("{rb_backend:?}"));
            }
            ("physics.soft_body", "nedo_soft_body") => {
                reject_unknown_params(&params, &["nx", "ny"])?;
                let nx = param_usize(&params, "nx", 6)?.clamp(2, 24);
                let ny = param_usize(&params, "ny", 6)?.clamp(2, 24);
                let report = execute_real_soft_body_nedo(nx, ny, NedoExecMode::Cpu)
                    .map_err(AgentError::ValidationFailed)?;
                metrics.insert("substeps_run".into(), report.substeps_run as f64);
                metrics.insert("initial_energy".into(), report.initial_energy);
                metrics.insert("final_energy".into(), report.final_energy);
                metrics.insert("initial_grad_rms".into(), f64::from(report.initial_grad_rms));
                metrics.insert("final_grad_rms".into(), f64::from(report.final_grad_rms));
                details.insert("tier_label".into(), report.tier_label);
            }
            ("physics.soft_body", "pure_xpbd") => {
                reject_unknown_params(&params, &[])?;
                let def = SoftBodyConfig::default();
                let pure = SoftBodyConfig::pure_xpbd_profile();
                def.validate()
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                pure.validate()
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                metrics.insert("default_steps".into(), def.steps as f64);
                metrics.insert("default_substeps".into(), def.substeps as f64);
                metrics.insert(
                    "pure_xpbd_ablation_disabled".into(),
                    if !pure.correction_ablation.enable_final_damping_ramp
                        && !pure.correction_ablation.enable_post_sim_projection
                        && !pure.correction_ablation.enable_final_joint_clamp
                    {
                        1.0
                    } else {
                        0.0
                    },
                );
                details.insert("profile".into(), "SoftBodyConfig::pure_xpbd_profile".into());
            }
            ("simulation.fem", "fem_direct_factor") => {
                reject_unknown_params(&params, &[])?;
                let mesh = TetMesh::structured_box(0.5, 0.1, 0.1, 4, 2, 2);
                let n_dofs = mesh.nodes.len() * 3;
                let cfg = default_fem_config();
                let mut builder = CsrBuilder::new(n_dofs, cfg.max_dofs)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                // Build SPD stiffness proxy via beam + 3D linear elasticity solve via DirectFactor.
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

                // Also exercise reusable DirectFactor directly over a tridiagonal SPD CSR matrix.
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
                metrics.insert("dof_count".into(), n_dofs as f64);
                metrics.insert("tet_max_disp_m".into(), max_disp);
                metrics.insert(
                    "multi_loadcase_ratio".into(),
                    sol2.last().copied().unwrap_or(0.0)
                        / sol1.last().copied().unwrap_or(1.0).max(1e-12),
                );
                details.insert("factorizer".into(), "fem::solver::DirectFactor".into());
            }
            ("simulation.fem", "fem_nonlinear_nedo") => {
                reject_unknown_params(&params, &["model"])?;
                let model_name = param_str(&params, "model", "stable_neohookean")?;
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
                metrics.insert("min_tet_jacobian".into(), nl.min_tet_jacobian);
                metrics.insert("max_disp_m".into(), max_disp);
                metrics.insert("initial_energy".into(), f64::from(nl.report.initial_energy));
                metrics.insert("final_energy".into(), f64::from(nl.report.final_energy));
                metrics.insert(
                    "initial_grad_rms".into(),
                    f64::from(nl.report.initial_grad_rms),
                );
                metrics.insert("final_grad_rms".into(), f64::from(nl.report.final_grad_rms));
                metrics.insert("iterations".into(), nl.report.iterations as f64);
                details.insert("model".into(), format!("{model:?}"));
                details.insert("solver".into(), "fem::nonlinear::solve_tet3d_nonlinear_nedo".into());
            }
            _ => {
                return Err(AgentError::UnsupportedCapability(format!(
                    "no Layer-3 runtime handler wired for '{capability_id}' backend '{}'",
                    backend.id
                )));
            }
        }

        Ok(ResponsePayload::BackendCompleted(BackendExecutionReport {
            capability_id,
            backend_id: backend.id,
            provider: backend.provider,
            maturity: backend.maturity,
            action,
            metrics,
            details,
            output_uri,
        }))
    }
}

pub const MAX_WASM_PAYLOAD_BYTES: usize = 262_144;
pub const MAX_WASM_FUEL_CEILING: u64 = 1_000_000;
pub const MAX_WASM_MEMORY_BYTES: usize = 16 * 1024 * 1024;

/// Minimal valid WASM 1.0 module exporting `eval(f64, f64) -> f64` computing `a * 2.0 + b`.
const DEFAULT_EVAL_WASM: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // WASM magic + v1
    0x01, 0x07, 0x01, 0x60, 0x02, 0x7c, 0x7c, 0x01, 0x7c, // Type section: (f64, f64) -> f64
    0x03, 0x02, 0x01, 0x00, // Function section: func 0 -> type 0
    0x07, 0x08, 0x01, 0x04, b'e', b'v', b'a', b'l', 0x00, 0x00, // Export section: "eval" -> func 0
    0x0a, 0x13, 0x01, 0x11, 0x00, // Code section: 1 func, 17-byte body, 0 locals
    0x20, 0x00, // local.get 0
    0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, // f64.const 2.0
    0xa2, // f64.mul
    0x20, 0x01, // local.get 1
    0xa0, // f64.add
    0x0b, // end
];

fn reject_unknown_params(
    params: &BTreeMap<String, JsonValue>,
    allowed: &[&str],
) -> Result<(), AgentError> {
    for key in params.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(AgentError::ValidationFailed(format!(
                "unknown parameter '{key}'"
            )));
        }
    }
    Ok(())
}

fn param_usize(
    params: &BTreeMap<String, JsonValue>,
    key: &str,
    default: usize,
) -> Result<usize, AgentError> {
    match params.get(key) {
        None => Ok(default),
        Some(v) => v.as_usize().map_err(|_| {
            AgentError::ValidationFailed(format!("parameter '{key}' must be a non-negative integer"))
        }),
    }
}

fn param_u64(
    params: &BTreeMap<String, JsonValue>,
    key: &str,
    default: u64,
) -> Result<u64, AgentError> {
    match params.get(key) {
        None => Ok(default),
        Some(v) => v.as_u64().map_err(|_| {
            AgentError::ValidationFailed(format!("parameter '{key}' must be a non-negative u64 integer"))
        }),
    }
}

fn param_f64(
    params: &BTreeMap<String, JsonValue>,
    key: &str,
    default: f64,
) -> Result<f64, AgentError> {
    match params.get(key) {
        None => Ok(default),
        Some(v) => {
            let val = v.as_f64().map_err(|_| {
                AgentError::ValidationFailed(format!("parameter '{key}' must be a finite number"))
            })?;
            if !val.is_finite() {
                return Err(AgentError::ValidationFailed(format!(
                    "parameter '{key}' must be finite"
                )));
            }
            Ok(val)
        }
    }
}

fn param_bool(
    params: &BTreeMap<String, JsonValue>,
    key: &str,
    default: bool,
) -> Result<bool, AgentError> {
    match params.get(key) {
        None => Ok(default),
        Some(v) => v.as_bool().map_err(|_| {
            AgentError::ValidationFailed(format!("parameter '{key}' must be a boolean"))
        }),
    }
}

fn param_str<'a>(
    params: &'a BTreeMap<String, JsonValue>,
    key: &str,
    default: &'a str,
) -> Result<&'a str, AgentError> {
    match params.get(key) {
        None => Ok(default),
        Some(v) => v.as_str().map_err(|_| {
            AgentError::ValidationFailed(format!("parameter '{key}' must be a string"))
        }),
    }
}

fn decode_hex_bytes(hex: &str) -> Result<Vec<u8>, AgentError> {
    let clean = hex.trim();
    if !clean.len().is_multiple_of(2) {
        return Err(AgentError::ValidationFailed(
            "wasm_hex must have even length".to_string(),
        ));
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for pair in clean.as_bytes().chunks_exact(2) {
        let s = std::str::from_utf8(pair)
            .map_err(|_| AgentError::ValidationFailed("invalid UTF-8 in wasm_hex".to_string()))?;
        let byte = u8::from_str_radix(s, 16)
            .map_err(|_| AgentError::ValidationFailed("invalid hex byte in wasm_hex".to_string()))?;
        out.push(byte);
    }
    Ok(out)
}

fn push_rt_box(
    tris: &mut Vec<GpuRtTriangle>,
    center: [f32; 3],
    half_ext: [f32; 3],
    material_id: u32,
) {
    let [cx, cy, cz] = center;
    let [hx, hy, hz] = half_ext;
    let c = [
        [cx - hx, cy - hy, cz - hz],
        [cx + hx, cy - hy, cz - hz],
        [cx + hx, cy + hy, cz - hz],
        [cx - hx, cy + hy, cz - hz],
        [cx - hx, cy - hy, cz + hz],
        [cx + hx, cy - hy, cz + hz],
        [cx + hx, cy + hy, cz + hz],
        [cx - hx, cy + hy, cz + hz],
    ];
    let quads = [
        ([4, 5, 6, 7], [0.0, 0.0, 1.0]),
        ([1, 0, 3, 2], [0.0, 0.0, -1.0]),
        ([0, 4, 7, 3], [-1.0, 0.0, 0.0]),
        ([5, 1, 2, 6], [1.0, 0.0, 0.0]),
        ([7, 6, 2, 3], [0.0, 1.0, 0.0]),
        ([0, 1, 5, 4], [0.0, -1.0, 0.0]),
    ];
    for ([a, b, c_i, d], n) in quads {
        for (p0, p1, p2) in [(c[a], c[b], c[c_i]), (c[a], c[c_i], c[d])] {
            tris.push(GpuRtTriangle {
                p0,
                material_id,
                e1: [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]],
                light_id: INVALID_ID,
                e2: [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]],
                flags: 0,
                n0: n,
                tangent_sign: 1.0,
                n1: n,
                _pad1: 0,
                n2: n,
                _pad2: 0,
                t0: [1.0, 0.0, 0.0],
                _pad3: 0,
                t1: [1.0, 0.0, 0.0],
                _pad4: 0,
                t2: [1.0, 0.0, 0.0],
                _pad5: 0,
                uv0: [0.0, 0.0],
                uv1: [1.0, 0.0],
                uv2: [0.0, 1.0],
                _pad6: [0, 0],
            });
        }
    }
}

fn build_agent_rt_scene(session: &AgentSession) -> (RtScene, RtCamera, RtEnvironment) {
    let mut rt_scene = RtScene::default();
    rt_scene.materials.push(GpuRtMaterial {
        base_color: [0.35, 0.38, 0.42],
        roughness: 0.85,
        material_type: MAT_DIFFUSE,
        ..GpuRtMaterial::default()
    });
    push_rt_box(&mut rt_scene.triangles, [0.0, -0.05, 0.0], [12.0, 0.05, 12.0], 0);

    let mut look_target = [0.0_f32, 0.8, 0.0];
    let mut first = true;
    for (ent_id, ent) in session.entities() {
        let m = session.materials().get(ent_id);
        let mat = if let Some(mat) = m {
            GpuRtMaterial {
                base_color: [
                    mat.base_color[0] as f32,
                    mat.base_color[1] as f32,
                    mat.base_color[2] as f32,
                ],
                roughness: (mat.roughness as f32).max(0.05),
                metallic: mat.metallic as f32,
                material_type: MAT_DIFFUSE,
                ..GpuRtMaterial::default()
            }
        } else {
            GpuRtMaterial {
                base_color: [0.7, 0.72, 0.76],
                roughness: 0.5,
                material_type: MAT_DIFFUSE,
                ..GpuRtMaterial::default()
            }
        };
        let mat_idx = rt_scene.materials.len() as u32;
        rt_scene.materials.push(mat);
        push_rt_box(
            &mut rt_scene.triangles,
            [ent.pos[0] as f32, ent.pos[1] as f32, ent.pos[2] as f32],
            [
                (ent.scale[0] * 0.5) as f32,
                (ent.scale[1] * 0.5) as f32,
                (ent.scale[2] * 0.5) as f32,
            ],
            mat_idx,
        );
        if first {
            look_target = [ent.pos[0] as f32, ent.pos[1] as f32, ent.pos[2] as f32];
            first = false;
        }
    }

    let cam = RtCamera::look_at(
        [look_target[0], look_target[1] + 1.8, look_target[2] + 4.8],
        look_target,
        [0.0, 1.0, 0.0],
        45.0_f32.to_radians(),
        0.0,
        5.0,
    );
    let env = RtEnvironment::default();
    (rt_scene, cam, env)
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

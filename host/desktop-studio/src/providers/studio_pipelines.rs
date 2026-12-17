//! Layer-3 providers for the four Studio UI pipelines declared in `studio_shell/schema.rs`:
//! `cad.brep_solid_and_export`, `dcc.physics_pathtrace_export`, `eda.pcb_drc_and_fab` and
//! `sim.fem_elasticity_solve`. Each provider takes exactly the inspector's field names,
//! rejects out-of-range values (no silent clamping) and runs the same Studio workflow the
//! panel runs. A dry run executes against a scratch document and publishes nothing.

use agent_api::{
    AgentError, AgentSession, BoundsPolicy, CapabilityContract, CapabilityOutcome,
    CapabilityProvider, ContractParameter, OutputFieldSpec, OutputShapeSpec, PolicyBudget,
    ProviderRegistry, ValidatedParams,
};
use asset_db::{AssetKind, sha256_hex};
use eda_pcb::{DesignRules, run_drc};
use live_link::{LiveDocument, MaterialSpec};
use std::collections::BTreeMap;

use super::contract_from_registry;
use super::simulation::execute_real_fem_solve;
use super::studio_workflows::{
    build_eda_pcb_board, execute_real_cad_solid, execute_real_eda_gerber,
};
use crate::capability_pipeline::{CapabilityPipeline, ScenePhysicsRenderSpec};
use crate::studio_shell::{CadStudioState, EdaStudioState, SimStudioState};

pub const CAD_CAPABILITY: &str = "cad.brep_solid_and_export";
pub const DCC_CAPABILITY: &str = "dcc.physics_pathtrace_export";
pub const EDA_CAPABILITY: &str = "eda.pcb_drc_and_fab";
pub const FEM_CAPABILITY: &str = "sim.fem_elasticity_solve";

const CAD_SOLIDS: [&str; 3] = ["filleted_bracket", "flanged_plate", "chamfered_block"];
const POLICIES: &[&str] = &[
    "reject_unknown_keys",
    "reject_wrong_types",
    "reject_out_of_range",
    "dry_run_uses_scratch_document",
];

pub fn register(reg: &mut ProviderRegistry) {
    reg.register(Box::new(CadSolidExportProvider::new()))
        .expect("register cad.brep_solid_and_export/brep_kernel");
    reg.register(Box::new(DccPhysicsPathtraceProvider::new()))
        .expect("register dcc.physics_pathtrace_export/path_tracer_cpu");
    reg.register(Box::new(EdaDrcFabProvider::new()))
        .expect("register eda.pcb_drc_and_fab/eda_pcb");
    reg.register(Box::new(FemElasticityProvider::new()))
        .expect("register sim.fem_elasticity_solve/fem_tet_linear");
}

fn strict_float(
    name: &str,
    description: &str,
    default: f64,
    min: f64,
    max: f64,
) -> ContractParameter {
    let mut p = ContractParameter::float_finite(name, description, default);
    p.spec.min_value = Some(min);
    p.spec.max_value = Some(max);
    p.bounds_policy = BoundsPolicy::StrictReject;
    p
}

fn failed(e: String) -> AgentError {
    AgentError::ValidationFailed(e)
}

/// Runs `body` on the caller's document, or on a scratch document for a dry run.
fn in_document<T>(
    session: &mut AgentSession,
    dry_run: bool,
    body: impl FnOnce(&mut LiveDocument) -> Result<T, AgentError>,
) -> Result<T, AgentError> {
    if dry_run {
        body(&mut LiveDocument::new())
    } else {
        body(&mut session.doc)
    }
}

fn scratch_session() -> AgentSession {
    AgentSession::new(PolicyBudget::default())
}

macro_rules! provider_identity {
    ($cap:expr, $backend:expr) => {
        fn capability_id(&self) -> &'static str {
            $cap
        }
        fn backend_id(&self) -> &'static str {
            $backend
        }
        fn contract(&self) -> &CapabilityContract {
            &self.contract
        }
        fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
            self.execute_in_session(&mut scratch_session(), true, params)
        }
    };
}

pub struct CadSolidExportProvider {
    contract: CapabilityContract,
}

impl CadSolidExportProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            CAD_CAPABILITY,
            "brep_kernel",
            &["build_and_export_step"],
            vec![
                ContractParameter::string_enum(
                    "solid_kind",
                    "B-Rep solid preset",
                    CAD_SOLIDS[0],
                    &CAD_SOLIDS,
                ),
                strict_float(
                    "length_mm",
                    "Box length along CAD X (mm)",
                    240.0,
                    1.0,
                    10_000.0,
                ),
                strict_float("fillet_r_mm", "Edge fillet radius (mm)", 12.0, 0.0, 500.0),
            ],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("face_count", "f64", "B-rep face count"),
                    OutputFieldSpec::new("edge_count", "f64", "B-rep edge count"),
                    OutputFieldSpec::new("vertex_count", "f64", "B-rep vertex count"),
                    OutputFieldSpec::new("volume_m3", "f64", "Solid volume (m^3)"),
                    OutputFieldSpec::new("mass_kg", "f64", "Solid mass (kg)"),
                    OutputFieldSpec::new("step_bytes", "f64", "STEP AP214 byte count"),
                ],
                vec![
                    OutputFieldSpec::new("sha256", "string", "SHA-256 of the published STEP file"),
                    OutputFieldSpec::new("part_id", "string", "Published LiveDocument part"),
                    OutputFieldSpec::new("format", "string", "STEP AP214"),
                ],
                true,
            ),
            POLICIES,
        );
        Self { contract }
    }
}

impl Default for CadSolidExportProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for CadSolidExportProvider {
    provider_identity!(CAD_CAPABILITY, "brep_kernel");

    fn execute_in_session(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        params: &ValidatedParams,
    ) -> Result<CapabilityOutcome, AgentError> {
        let kind = params.req_str("solid_kind")?;
        let solid_kind_idx = CAD_SOLIDS.iter().position(|k| *k == kind).ok_or_else(|| {
            AgentError::ValidationFailed(format!("unsupported solid_kind '{kind}'"))
        })?;
        let mut cad = CadStudioState {
            solid_kind_idx,
            ..CadStudioState::default()
        };
        cad.dims_m[0] = (params.req_f64("length_mm")? / 1000.0) as f32;
        cad.fillet_r_m = (params.req_f64("fillet_r_mm")? / 1000.0) as f32;
        let (res, uri, sha) = in_document(session, dry_run, |doc| {
            let res = execute_real_cad_solid(&mut cad, doc, MaterialSpec::structural_steel())
                .map_err(failed)?;
            let uri = format!("cad://exports/{}.step", res.part_id);
            let sha = sha256_hex(res.step_text.as_bytes());
            let meta = BTreeMap::from([
                ("format".to_string(), "step-ap214".to_string()),
                ("part_id".to_string(), res.part_id.clone()),
                ("sha256".to_string(), sha.clone()),
            ]);
            doc.db.upsert(
                &uri,
                AssetKind::BrepPart,
                res.step_text.as_bytes().to_vec(),
                meta,
            );
            Ok((res, uri, sha))
        })?;
        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.output_uri = Some(uri);
        out.metrics
            .insert("face_count".into(), res.face_count as f64);
        out.metrics
            .insert("edge_count".into(), res.edge_count as f64);
        out.metrics
            .insert("vertex_count".into(), res.vertex_count as f64);
        out.metrics.insert("volume_m3".into(), res.volume_m3);
        out.metrics.insert("mass_kg".into(), res.mass_kg);
        out.metrics
            .insert("step_bytes".into(), res.step_text.len() as f64);
        out.details.insert("sha256".into(), sha);
        out.details.insert("part_id".into(), res.part_id);
        out.details.insert("format".into(), "STEP AP214".into());
        Ok(out)
    }
}

pub struct DccPhysicsPathtraceProvider {
    contract: CapabilityContract,
}

impl DccPhysicsPathtraceProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            DCC_CAPABILITY,
            "path_tracer_cpu",
            &["drop_render_png"],
            vec![
                ContractParameter::uint_strict(
                    "samples_per_pixel",
                    "Path tracer samples per pixel",
                    8,
                    1,
                    1024,
                ),
                ContractParameter::bool_opt("denoise", "Joint A-Trous denoise", true),
            ],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("final_y_m", "f64", "Rest height of the dropped box (m)"),
                    OutputFieldSpec::new("steps", "f64", "Executed physics steps"),
                    OutputFieldSpec::new("png_bytes", "f64", "Published PNG byte count"),
                    OutputFieldSpec::new("width", "f64", "Render width (px)"),
                    OutputFieldSpec::new("height", "f64", "Render height (px)"),
                ],
                vec![
                    OutputFieldSpec::new("sha256", "string", "SHA-256 of the published PNG"),
                    OutputFieldSpec::new("denoise", "string", "Whether the denoiser ran"),
                ],
                true,
            ),
            POLICIES,
        );
        Self { contract }
    }
}

impl Default for DccPhysicsPathtraceProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for DccPhysicsPathtraceProvider {
    provider_identity!(DCC_CAPABILITY, "path_tracer_cpu");

    fn execute_in_session(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        params: &ValidatedParams,
    ) -> Result<CapabilityOutcome, AgentError> {
        let spec = ScenePhysicsRenderSpec {
            part_id: "agent_drop_box".into(),
            dims_mm: [200.0, 200.0, 200.0],
            material: MaterialSpec::structural_steel(),
            drop_height_m: 1.5,
            physics_steps: 60,
            dt_s: 1.0 / 60.0,
            width: 96,
            height: 64,
            spp: params.req_u64("samples_per_pixel")? as u32,
            seed: 7,
            denoise: params.req_bool("denoise")?,
        };
        let report = in_document(session, dry_run, |doc| {
            CapabilityPipeline::new()
                .render_scene_physics_png(doc, &spec)
                .map_err(failed)
        })?;
        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.output_uri = Some(report.render_uri);
        out.metrics
            .insert("final_y_m".into(), report.physics.final_y_m);
        out.metrics
            .insert("steps".into(), report.physics.steps as f64);
        out.metrics
            .insert("png_bytes".into(), report.png_bytes.len() as f64);
        out.metrics.insert("width".into(), f64::from(spec.width));
        out.metrics.insert("height".into(), f64::from(spec.height));
        out.details.insert("sha256".into(), report.png_sha256);
        out.details
            .insert("denoise".into(), spec.denoise.to_string());
        Ok(out)
    }
}

pub struct EdaDrcFabProvider {
    contract: CapabilityContract,
}

impl EdaDrcFabProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            EDA_CAPABILITY,
            "eda_pcb",
            &["drc_and_gerber"],
            vec![
                strict_float(
                    "min_clearance_mm",
                    "Minimum copper clearance (mm)",
                    0.20,
                    0.05,
                    5.0,
                ),
                strict_float(
                    "min_edge_clearance_mm",
                    "Board edge clearance (mm)",
                    0.30,
                    0.05,
                    5.0,
                ),
                ContractParameter::string_enum(
                    "active_layer",
                    "Copper layer reported as the output",
                    "top",
                    &["top", "bottom"],
                ),
            ],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("drc_violations", "f64", "Kernel DRC violations"),
                    OutputFieldSpec::new("gerber_bytes", "f64", "Active layer RS-274X byte count"),
                    OutputFieldSpec::new("drill_bytes", "f64", "Excellon drill byte count"),
                ],
                vec![
                    OutputFieldSpec::new("sha256", "string", "SHA-256 of the active layer Gerber"),
                    OutputFieldSpec::new("layer", "string", "Active copper layer"),
                ],
                true,
            ),
            POLICIES,
        );
        Self { contract }
    }
}

impl Default for EdaDrcFabProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for EdaDrcFabProvider {
    provider_identity!(EDA_CAPABILITY, "eda_pcb");

    fn execute_in_session(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        params: &ValidatedParams,
    ) -> Result<CapabilityOutcome, AgentError> {
        let layer = params.req_str("active_layer")?.to_string();
        let mut eda = EdaStudioState {
            active_layer: u8::from(layer == "bottom"),
            ..EdaStudioState::default()
        };
        let rules = DesignRules {
            min_clearance_mm: params.req_f64("min_clearance_mm")?,
            min_edge_clearance_mm: params.req_f64("min_edge_clearance_mm")?,
            ..DesignRules::default()
        };
        let board = build_eda_pcb_board(&eda).map_err(failed)?;
        let report = run_drc(&board, &rules).map_err(|e| failed(e.to_string()))?;
        if !report.passed || !report.violations.is_empty() {
            return Err(AgentError::ValidationFailed(format!(
                "DRC failed with {} violation(s); nothing was published",
                report.violations.len()
            )));
        }
        let (uri, gerber, drill) = in_document(session, dry_run, |doc| {
            execute_real_eda_gerber(&mut eda, doc).map_err(failed)
        })?;
        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.output_uri = Some(uri);
        out.metrics.insert("drc_violations".into(), 0.0);
        out.metrics
            .insert("gerber_bytes".into(), gerber.len() as f64);
        out.metrics.insert("drill_bytes".into(), drill.len() as f64);
        out.details
            .insert("sha256".into(), sha256_hex(gerber.as_bytes()));
        out.details.insert("layer".into(), layer);
        Ok(out)
    }
}

pub struct FemElasticityProvider {
    contract: CapabilityContract,
}

impl FemElasticityProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            FEM_CAPABILITY,
            "fem_tet_linear",
            &["solve_static"],
            vec![
                strict_float("load_kn", "Tip / end load (kN)", 12.0, 0.1, 500.0),
                strict_float("stiffness_gpa", "Young's modulus (GPa)", 200.0, 1.0, 1000.0),
                strict_float("length_m", "Span length (m)", 2.0, 0.05, 20.0),
            ],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new(
                        "max_deflection_m",
                        "f64",
                        "Peak vertical displacement (m)",
                    ),
                    OutputFieldSpec::new(
                        "max_von_mises_pa",
                        "f64",
                        "Peak recovered von Mises stress (Pa)",
                    ),
                    OutputFieldSpec::new("tet_count", "f64", "Tetrahedra in the solved mesh"),
                    OutputFieldSpec::new("dof_count", "f64", "Solved degrees of freedom"),
                ],
                vec![
                    OutputFieldSpec::new("sha256", "string", "SHA-256 of the published study"),
                    OutputFieldSpec::new("solver", "string", "Studio FEM pipeline"),
                ],
                true,
            ),
            POLICIES,
        );
        Self { contract }
    }
}

impl Default for FemElasticityProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for FemElasticityProvider {
    provider_identity!(FEM_CAPABILITY, "fem_tet_linear");

    fn execute_in_session(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        params: &ValidatedParams,
    ) -> Result<CapabilityOutcome, AgentError> {
        let mut sim = SimStudioState {
            load_kn: params.req_f64("load_kn")? as f32,
            stiffness_gpa: params.req_f64("stiffness_gpa")? as f32,
            length_m: params.req_f64("length_m")? as f32,
            ..SimStudioState::default()
        };
        let (res, sha) = in_document(session, dry_run, |doc| {
            let res = execute_real_fem_solve(&mut sim, doc).map_err(failed)?;
            let record = doc
                .db
                .get_by_uri(&res.asset_uri)
                .ok_or_else(|| failed("missing FEM study".into()))?;
            let sha = sha256_hex(&record.payload);
            Ok((res, sha))
        })?;
        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.output_uri = Some(res.asset_uri);
        out.metrics
            .insert("max_deflection_m".into(), res.max_deflection_m);
        out.metrics
            .insert("max_von_mises_pa".into(), res.max_von_mises_pa);
        out.metrics.insert("tet_count".into(), res.tet_count as f64);
        out.metrics.insert("dof_count".into(), res.dof_count as f64);
        out.details.insert("sha256".into(), sha);
        out.details.insert(
            "solver".into(),
            "providers::simulation::execute_real_fem_solve".into(),
        );
        Ok(out)
    }
}

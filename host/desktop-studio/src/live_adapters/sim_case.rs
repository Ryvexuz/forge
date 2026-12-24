//! Adapts the open Sim Analysis case/document to a live 3D Tet10 FEM run.
//!
//! [`extract_sim_case_spec`] snapshots the authored parameters of the open
//! [`SimStudioState`] (`preset_idx`, `supported_strip`, `load_kn`,
//! `stiffness_gpa`, `length_m`), and [`sim_case_spec_from_project_doc`] builds
//! the same validated [`SimCaseSpec`] directly from a persisted `"sim_analysis"`
//! project document payload.
//!
//! [`run_sim_case`] runs the exact same 3D quadratic Tet10 solver as the Sim
//! Studio UI (`capability_pipeline::execute_real_fem_solve` or
//! `check_fem_mesh`), so all physical results (deflection, stress, profile,
//! safety factor, natural frequency, and mesh-refinement metrics) are identical
//! to the UI solve for the same case; session-local revision and source-asset
//! metadata fields in `beam_solution.json` reflect the isolated solve context.
//!
//! All inputs and the output directory are validated fail-closed before any
//! solver runs, file is written, or `AssetDb` record is published.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use asset_db::{AssetDb, AssetId, AssetKind};
use foundation::json::{JsonValue, parse_json, to_json_pretty};
use foundation::sha256::sha256_hex;
use live_link::LiveDocument;

use crate::bridge_support::{
    BridgeSupportError, PublishFailure, is_windows_reserved_name, publish_staged_dir_with_commit,
    validate_output_dir,
};
use crate::capability_pipeline::{FemPipelineResult, check_fem_mesh, execute_real_fem_solve};
use crate::project_docs::sim_analysis;
use crate::studio_shell::SimStudioState;

const BEAM: &str = "beam_solution.json";
const PROFILE: &str = "profile.csv";
const MANIFEST: &str = "case_manifest.json";

/// Canonical schema identifier of the live Sim case manifest JSON.
pub const SIM_CASE_SCHEMA: &str = "forge.sim.live_case.v1";
/// URI prefix of artifacts registered in [`AssetDb`].
pub const SIM_CASE_URI_PREFIX: &str = "sim://live_case";

/// The direct adapter adds manifest -> solution and manifest -> profile
/// against the existing graph. A worker starts with an empty DB, so check
/// those same reverse paths before replacing any prior output ancestry.
pub(crate) fn check_manifest_edges(db: &AssetDb, name: &str) -> Result<(), String> {
    let prefix = format!("{SIM_CASE_URI_PREFIX}/{name}");
    let Some(manifest) = db.get_by_uri(&format!("{prefix}/{MANIFEST}")) else {
        return Ok(());
    };
    let dependents = db.transitive_dependents(manifest.id);
    for file in [BEAM, PROFILE] {
        if let Some(input) = db.get_by_uri(&format!("{prefix}/{file}"))
            && dependents.contains(&input.id)
        {
            return Err(asset_db::AssetDbError::CycleDetected {
                from: manifest.id,
                to: input.id,
            }
            .to_string());
        }
    }
    Ok(())
}

/// Longest accepted run name, in bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Number of supported beam load cases (`Cantilever`, `SimplySupported`, `CombinedCantilever`).
pub const PRESET_COUNT: usize = 3;
/// Minimum accepted load magnitude in kilonewtons (matches `project_docs::sim_analysis`).
pub const MIN_LOAD_KN: f32 = 0.1;
/// Maximum accepted load magnitude in kilonewtons (matches `project_docs::sim_analysis`).
pub const MAX_LOAD_KN: f32 = 500.0;
/// Minimum accepted Young's modulus in gigapascals (matches `project_docs::sim_analysis`).
pub const MIN_STIFFNESS_GPA: f32 = 1.0;
/// Maximum accepted Young's modulus in gigapascals (matches `project_docs::sim_analysis`).
pub const MAX_STIFFNESS_GPA: f32 = 1000.0;
/// Minimum accepted beam length in metres (matches `project_docs::sim_analysis`).
pub const MIN_LENGTH_M: f32 = 0.05;
/// Maximum accepted beam length in metres (matches `project_docs::sim_analysis`).
pub const MAX_LENGTH_M: f32 = 20.0;

/// Fail-closed error returned when adapting or running the open Sim case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimCaseAdapterError {
    /// Run name, Sim document parameters, or output directory are invalid.
    InvalidSpec(String),
    /// The underlying 3D Tet10 FEM solver failed.
    Solve(String),
    /// Serializing outputs or publishing into [`AssetDb`] failed.
    Publish(String),
    /// Writing an artifact file failed.
    Io { path: PathBuf, message: String },
}

impl fmt::Display for SimCaseAdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(m) => write!(f, "invalid Sim case input: {m}"),
            Self::Solve(m) => write!(f, "Sim case FEM solve failed: {m}"),
            Self::Publish(m) => write!(f, "cannot publish Sim case artifacts: {m}"),
            Self::Io { path, message } => {
                write!(f, "I/O error at `{}`: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for SimCaseAdapterError {}

/// Validated snapshot of the open Sim Analysis case/document.
#[derive(Debug, Clone, PartialEq)]
pub struct SimCaseSpec {
    /// Path-safe run name used for output files and `AssetDb` URIs.
    pub name: String,
    /// Load-case index (`0` = cantilever, `1` = simply supported, `2` = combined cantilever).
    pub preset_idx: usize,
    /// When `preset_idx == 1`, spreads the midspan load uniformly over the middle quarter.
    pub supported_strip: bool,
    /// Applied load magnitude in kilonewtons.
    pub load_kn: f32,
    /// Young's modulus in gigapascals.
    pub stiffness_gpa: f32,
    /// Beam span in metres.
    pub length_m: f32,
    /// When `true`, also runs the 2x refined mesh convergence check (matching UI `SimCheckMesh`).
    pub check_mesh: bool,
}

impl SimCaseSpec {
    /// Canonical load-case name matching [`SimStudioState::preset_name`].
    #[must_use]
    pub fn case_name(&self) -> &'static str {
        match self.preset_idx {
            0 => "CANTILEVER_BEAM",
            1 if self.supported_strip => "SUPPORTED_STRIP",
            1 => "SIMPLY_SUPPORTED",
            _ => "COMBINED_CANTILEVER",
        }
    }

    /// Validates the run name and all authored Sim parameters fail-closed.
    pub fn validate(&self) -> Result<(), SimCaseAdapterError> {
        validate_run_name(&self.name)?;
        if self.preset_idx >= PRESET_COUNT {
            return Err(SimCaseAdapterError::InvalidSpec(format!(
                "preset_idx {} out of range (expected 0..{PRESET_COUNT})",
                self.preset_idx
            )));
        }
        validate_f32_range("load_kn", self.load_kn, MIN_LOAD_KN, MAX_LOAD_KN)?;
        validate_f32_range(
            "stiffness_gpa",
            self.stiffness_gpa,
            MIN_STIFFNESS_GPA,
            MAX_STIFFNESS_GPA,
        )?;
        validate_f32_range("length_m", self.length_m, MIN_LENGTH_M, MAX_LENGTH_M)?;
        Ok(())
    }

    /// Materializes a fresh [`SimStudioState`] initialized with these exact
    /// authored parameters and no stale cached display/solver fields.
    #[must_use]
    pub fn to_sim_state(&self) -> SimStudioState {
        let mut sim = SimStudioState {
            surface: None,
            preset_idx: self.preset_idx,
            supported_strip: self.supported_strip,
            relative_stress: None,
            load_kn: self.load_kn,
            stiffness_gpa: self.stiffness_gpa,
            length_m: self.length_m,
            max_deflection_mm: 0.0,
            max_stress_mpa: 0.0,
            safety_factor: None,
            natural_freq_hz: None,
            solver_label: "1D BEAM ANALYTIC".to_owned(),
            profile_y: [0.0; 16],
            solve_count: 0,
        };
        sim.solve_fem();
        sim
    }
}

/// One published artifact file produced by [`run_sim_case`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimCaseArtifact {
    pub uri: String,
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
    pub asset_id: AssetId,
}

/// Structured report returned by [`run_sim_case`].
#[derive(Debug, Clone)]
pub struct SimCaseReport {
    pub name: String,
    pub case_name: String,
    pub check_mesh: bool,
    /// Authoritative 3D Tet10 FEM result from the same provider as the Sim Studio UI.
    pub solution: FemPipelineResult,
    /// Solved deflection in mm (equal to UI `SimStudioState::max_deflection_mm`).
    pub max_deflection_mm: f32,
    /// Solved peak von Mises stress in MPa (equal to UI `SimStudioState::max_stress_mpa`).
    pub max_stress_mpa: f32,
    /// Dimensionless centreline deflection profile (equal to UI `SimStudioState::profile_y`).
    pub profile_y: [f32; 16],
    /// Per-station stress relative to peak (equal to UI `SimStudioState::relative_stress`).
    pub relative_stress: Option<[f32; 16]>,
    /// Solver label (equal to UI `SimStudioState::solver_label`).
    pub solver_label: String,
    /// Canonical JSON emitted by the FEM solver (`sim://fem/beam_solution.json`),
    /// matching the UI solve on all physical and numerical result fields.
    pub beam_solution_json: String,
    /// Artifact for `beam_solution.json` (same solver report schema and physical results as the UI solve).
    pub beam_solution: SimCaseArtifact,
    /// Artifact for `profile.csv` (16-station deflection and relative stress table).
    pub profile_csv: SimCaseArtifact,
    /// Artifact for `case_manifest.json` linking inputs, summary metrics, and artifact hashes.
    pub manifest: SimCaseArtifact,
}

/// Extracts and validates a [`SimCaseSpec`] from the open [`SimStudioState`].
pub fn extract_sim_case_spec(
    name: &str,
    sim: &SimStudioState,
    check_mesh: bool,
) -> Result<SimCaseSpec, SimCaseAdapterError> {
    let spec = SimCaseSpec {
        name: name.to_owned(),
        preset_idx: sim.preset_idx,
        supported_strip: sim.supported_strip,
        load_kn: sim.load_kn,
        stiffness_gpa: sim.stiffness_gpa,
        length_m: sim.length_m,
        check_mesh,
    };
    spec.validate()?;
    Ok(spec)
}

/// Parses and validates a [`SimCaseSpec`] directly from a persisted
/// `"sim_analysis"` project document JSON payload.
pub fn sim_case_spec_from_project_doc(
    name: &str,
    payload: &str,
    check_mesh: bool,
) -> Result<SimCaseSpec, SimCaseAdapterError> {
    let prepared = sim_analysis::prepare(payload).map_err(SimCaseAdapterError::InvalidSpec)?;
    let spec = SimCaseSpec {
        name: name.to_owned(),
        preset_idx: prepared.preset_idx(),
        supported_strip: prepared.supported_strip(),
        load_kn: prepared.load_kn(),
        stiffness_gpa: prepared.stiffness_gpa(),
        length_m: prepared.length_m(),
        check_mesh,
    };
    spec.validate()?;
    Ok(spec)
}

/// Solves `spec` using the exact same 3D Tet10 provider as the Sim Studio UI,
/// writes deterministic artifacts into `out_dir`, and registers them in `db`.
///
/// Nothing is written or registered on error. All dependencies are validated
/// before staging, and only a successful file swap adopts the database.
/// If external changes prevent restoring an earlier file, the I/O error
/// identifies the retained backup for manual recovery. Other processes must
/// not change the directory during publication.
pub fn run_sim_case(
    spec: &SimCaseSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<SimCaseReport, SimCaseAdapterError> {
    spec.validate()?;
    let [beam_path, profile_path, manifest_path] = validate_outputs(out_dir)?;

    let mut sim = spec.to_sim_state();
    let mut live_doc = LiveDocument::new();
    let solution = if spec.check_mesh {
        check_fem_mesh(&mut sim, &mut live_doc)
    } else {
        execute_real_fem_solve(&mut sim, &mut live_doc)
    }
    .map_err(SimCaseAdapterError::Solve)?;

    let ui_record = live_doc.db.get_by_uri(&solution.asset_uri).ok_or_else(|| {
        SimCaseAdapterError::Solve("FEM solver did not publish beam_solution.json".into())
    })?;
    let beam_solution_json = String::from_utf8(ui_record.payload.to_vec())
        .map_err(|e| SimCaseAdapterError::Publish(format!("FEM report is not UTF-8: {e}")))?;

    let profile_text = build_profile_csv(&sim.profile_y, sim.relative_stress.as_ref());
    let beam_bytes = beam_solution_json.as_bytes();
    let beam_len = beam_bytes.len() as u64;
    let profile_bytes = profile_text.as_bytes();
    let profile_len = profile_bytes.len() as u64;
    let beam_sha = sha256_hex(beam_bytes);
    let profile_sha = sha256_hex(profile_bytes);

    let uri_prefix = format!("{SIM_CASE_URI_PREFIX}/{}", spec.name);
    let beam_uri = format!("{uri_prefix}/{BEAM}");
    let profile_uri = format!("{uri_prefix}/{PROFILE}");
    let manifest_uri = format!("{uri_prefix}/{MANIFEST}");

    let manifest_json = build_manifest_json(
        spec,
        &sim,
        &solution,
        &beam_uri,
        &beam_sha,
        &beam_solution_json,
        &profile_uri,
        &profile_sha,
        profile_len,
    )?;
    let manifest_bytes = manifest_json.as_bytes();
    let manifest_len = manifest_bytes.len() as u64;
    let manifest_sha = sha256_hex(manifest_bytes);

    // Both existing records and queued subscriber events must survive a
    // rejected edge, including a cycle on the last manifest dependency.
    let mut candidate = db.clone();
    let mut beam_meta = BTreeMap::new();
    beam_meta.insert("format".into(), "fem_json".into());
    beam_meta.insert("case".into(), spec.case_name().into());
    beam_meta.insert("solver".into(), sim.solver_label.clone());
    beam_meta.insert("sha256".into(), beam_sha.clone());
    let beam_id = candidate.upsert(
        &beam_uri,
        AssetKind::Generic,
        beam_bytes.to_vec(),
        beam_meta,
    );

    let mut profile_meta = BTreeMap::new();
    profile_meta.insert("format".into(), "csv".into());
    profile_meta.insert("case".into(), spec.case_name().into());
    profile_meta.insert("sha256".into(), profile_sha.clone());
    let profile_id = candidate.upsert(
        &profile_uri,
        AssetKind::Generic,
        profile_bytes.to_vec(),
        profile_meta,
    );

    let mut manifest_meta = BTreeMap::new();
    manifest_meta.insert("schema".into(), SIM_CASE_SCHEMA.into());
    manifest_meta.insert("case".into(), spec.case_name().into());
    manifest_meta.insert("solver".into(), sim.solver_label.clone());
    manifest_meta.insert("sha256".into(), manifest_sha.clone());
    let manifest_id = candidate.upsert(
        &manifest_uri,
        AssetKind::Generic,
        manifest_bytes.to_vec(),
        manifest_meta,
    );
    candidate
        .add_dependency(manifest_id, beam_id)
        .map_err(|e| SimCaseAdapterError::Publish(e.to_string()))?;
    candidate
        .add_dependency(manifest_id, profile_id)
        .map_err(|e| SimCaseAdapterError::Publish(e.to_string()))?;

    let files = [
        (BEAM, beam_bytes),
        (PROFILE, profile_bytes),
        (MANIFEST, manifest_bytes),
    ];
    let publication = {
        // The shared staging helper requires serialized writers to the same
        // directory. Keep the solver and all DB preparation outside this lock.
        static PUBLISH: Mutex<()> = Mutex::new(());
        let _writer = PUBLISH.lock().unwrap_or_else(|error| error.into_inner());
        publish_staged_dir_with_commit(out_dir, &files, |_| *db = candidate)
    };
    let committed = publication.map_err(|failure| {
        let (path, error) = match failure {
            PublishFailure::Rejected(error) | PublishFailure::Restored(error) => {
                (out_dir.to_owned(), error)
            }
            // The error describes every affected path. Also expose the first
            // recoverable backup as a native path for programmatic callers.
            PublishFailure::Retained { error, backups } => (
                backups
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| out_dir.to_owned()),
                error,
            ),
        };
        SimCaseAdapterError::Io {
            path,
            message: error.to_string(),
        }
    })?;
    if let Some(warning) = committed.cleanup_warning {
        // The files and DB are authoritative. Returning Err here would invite
        // callers to discard a successful publication or retry it blindly.
        let _ = writeln!(
            io::stderr(),
            "Sim case committed with cleanup warning: {warning}"
        );
    }

    Ok(SimCaseReport {
        name: spec.name.clone(),
        case_name: spec.case_name().to_owned(),
        check_mesh: spec.check_mesh,
        solution,
        max_deflection_mm: sim.max_deflection_mm,
        max_stress_mpa: sim.max_stress_mpa,
        profile_y: sim.profile_y,
        relative_stress: sim.relative_stress,
        solver_label: sim.solver_label,
        beam_solution_json,
        beam_solution: SimCaseArtifact {
            uri: beam_uri,
            path: beam_path,
            sha256: beam_sha,
            bytes: beam_len,
            asset_id: beam_id,
        },
        profile_csv: SimCaseArtifact {
            uri: profile_uri,
            path: profile_path,
            sha256: profile_sha,
            bytes: profile_len,
            asset_id: profile_id,
        },
        manifest: SimCaseArtifact {
            uri: manifest_uri,
            path: manifest_path,
            sha256: manifest_sha,
            bytes: manifest_len,
            asset_id: manifest_id,
        },
    })
}

fn validate_run_name(name: &str) -> Result<(), SimCaseAdapterError> {
    let valid = !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && !name.starts_with('-')
        && !is_windows_reserved_name(name)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid {
        Ok(())
    } else {
        Err(SimCaseAdapterError::InvalidSpec(format!(
            "bad run name '{name}' (expected 1..={MAX_NAME_LEN} ASCII [A-Za-z0-9_-], not starting with '-' or reserved)"
        )))
    }
}

fn validate_f32_range(
    field: &str,
    value: f32,
    min: f32,
    max: f32,
) -> Result<(), SimCaseAdapterError> {
    if !value.is_finite() || !(min..=max).contains(&value) {
        return Err(SimCaseAdapterError::InvalidSpec(format!(
            "{field} ({value}) out of range (expected finite {min}..={max})"
        )));
    }
    Ok(())
}

fn validate_outputs(out_dir: &Path) -> Result<[PathBuf; 3], SimCaseAdapterError> {
    validate_output_dir(out_dir).map_err(|error| match error {
        BridgeSupportError::Io(message) => SimCaseAdapterError::Io {
            path: out_dir.to_owned(),
            message,
        },
        other => SimCaseAdapterError::InvalidSpec(other.to_string()),
    })?;
    let paths = [BEAM, PROFILE, MANIFEST].map(|name| out_dir.join(name));
    // Reject known conflicts before an expensive solve. The shared publisher
    // checks again before staging and before each swap.
    for path in &paths {
        let message = match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => continue,
            Ok(_) => "expected a regular file or a vacant path".to_owned(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => error.to_string(),
        };
        return Err(SimCaseAdapterError::Io {
            path: path.clone(),
            message,
        });
    }
    Ok(paths)
}

fn build_profile_csv(profile_y: &[f32; 16], relative_stress: Option<&[f32; 16]>) -> String {
    let mut csv = String::from("station,u,deflection_norm,stress_norm\n");
    for (idx, &deflection) in profile_y.iter().enumerate() {
        let u = idx as f64 / 15.0;
        let stress = relative_stress.map_or(0.0, |s| s[idx]);
        let _ = writeln!(csv, "{idx},{u:.6},{deflection:.6},{stress:.6}");
    }
    csv
}

#[allow(clippy::too_many_arguments)]
fn build_manifest_json(
    spec: &SimCaseSpec,
    sim: &SimStudioState,
    solution: &FemPipelineResult,
    beam_uri: &str,
    beam_sha: &str,
    beam_json: &str,
    profile_uri: &str,
    profile_sha: &str,
    profile_bytes: u64,
) -> Result<String, SimCaseAdapterError> {
    let mut root = BTreeMap::new();
    root.insert(
        "schema".to_owned(),
        JsonValue::String(SIM_CASE_SCHEMA.to_owned()),
    );
    root.insert("name".to_owned(), JsonValue::String(spec.name.clone()));
    root.insert(
        "case".to_owned(),
        JsonValue::String(spec.case_name().to_owned()),
    );
    root.insert(
        "preset_idx".to_owned(),
        JsonValue::Int(spec.preset_idx as i64),
    );
    root.insert(
        "supported_strip".to_owned(),
        JsonValue::Bool(spec.supported_strip),
    );
    root.insert(
        "load_kn".to_owned(),
        JsonValue::Float(f64::from(spec.load_kn)),
    );
    root.insert(
        "stiffness_gpa".to_owned(),
        JsonValue::Float(f64::from(spec.stiffness_gpa)),
    );
    root.insert(
        "length_m".to_owned(),
        JsonValue::Float(f64::from(spec.length_m)),
    );
    root.insert("check_mesh".to_owned(), JsonValue::Bool(spec.check_mesh));
    root.insert(
        "solver".to_owned(),
        JsonValue::String(sim.solver_label.clone()),
    );
    root.insert("tets".to_owned(), JsonValue::Int(solution.tet_count as i64));
    root.insert("dofs".to_owned(), JsonValue::Int(solution.dof_count as i64));
    root.insert(
        "max_deflection_m".to_owned(),
        JsonValue::Float(solution.max_deflection_m),
    );
    root.insert(
        "max_deflection_mm".to_owned(),
        JsonValue::Float(f64::from(sim.max_deflection_mm)),
    );
    root.insert(
        "max_von_mises_pa".to_owned(),
        JsonValue::Float(solution.max_von_mises_pa),
    );
    root.insert(
        "max_stress_mpa".to_owned(),
        JsonValue::Float(f64::from(sim.max_stress_mpa)),
    );
    root.insert(
        "rms_von_mises_pa".to_owned(),
        JsonValue::Float(solution.rms_von_mises_pa),
    );
    root.insert(
        "safety_factor".to_owned(),
        solution
            .safety_factor
            .map_or(JsonValue::Null, JsonValue::Float),
    );
    root.insert(
        "natural_freq_hz".to_owned(),
        solution
            .natural_freq_hz
            .map_or(JsonValue::Null, JsonValue::Float),
    );
    // The summary always describes the base solve. Copy the qualification
    // and doubled mesh from the exact payload linked below. Reconstructing
    // them from the f32 display values would give different change ratios.
    let JsonValue::Object(mut evidence) = parse_json(beam_json)
        .map_err(|e| SimCaseAdapterError::Publish(format!("read FEM evidence: {e}")))?
    else {
        return Err(SimCaseAdapterError::Publish(
            "FEM report is not an object".into(),
        ));
    };
    root.insert("result_mesh".into(), JsonValue::String("base".into()));
    for key in [
        "element",
        "mesh_cells",
        "support_model",
        "load_location",
        "loaded_mean_deflection_m",
        "peak_position_m",
        "stress_recovery",
        "stress_verified",
        "safety_factor_verified",
        "safety_factor_basis",
        "mesh_convergence_verified",
        "mesh_convergence_status",
        "mesh_convergence_tol_pct",
        "refinement",
        "converged_max_von_mises_pa",
        "converged_sf",
        "beam_model",
        "beam_tip_deflection_mm",
        "beam_midspan_deflection_mm",
        "frequency_model",
    ] {
        let value = evidence
            .remove(key)
            .ok_or_else(|| SimCaseAdapterError::Publish(format!("FEM report lacks {key}")))?;
        root.insert(key.into(), value);
    }

    let artifacts = BTreeMap::from([
        (
            "beam_solution".to_owned(),
            JsonValue::Object(BTreeMap::from([
                ("uri".to_owned(), JsonValue::String(beam_uri.to_owned())),
                ("sha256".to_owned(), JsonValue::String(beam_sha.to_owned())),
                ("bytes".to_owned(), JsonValue::Int(beam_json.len() as i64)),
            ])),
        ),
        (
            "profile_csv".to_owned(),
            JsonValue::Object(BTreeMap::from([
                ("uri".to_owned(), JsonValue::String(profile_uri.to_owned())),
                (
                    "sha256".to_owned(),
                    JsonValue::String(profile_sha.to_owned()),
                ),
                ("bytes".to_owned(), JsonValue::Int(profile_bytes as i64)),
            ])),
        ),
    ]);
    root.insert("artifacts".to_owned(), JsonValue::Object(artifacts));

    to_json_pretty(&JsonValue::Object(root))
        .map_err(|e| SimCaseAdapterError::Publish(format!("encode case manifest JSON: {e}")))
}

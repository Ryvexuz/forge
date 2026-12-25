//! Beam results must keep the base solve, doubled mesh and 1D reference distinct.
//! The near-support or line-load peak is a preview even when meshes agree.
use crate::scratch;

use std::{collections::BTreeMap, fs, path::PathBuf, sync::Arc};

use asset_db::AssetDb;
use desktop_studio::{
    DesktopStudioApp,
    capability_pipeline::{
        check_cad_fem_mesh, default_fem_config, execute_real_fem_solve,
        execute_real_fem_solve_with_spec, verify_fem_export,
    },
    live_runs::sim_case::{SimCaseSpec, run_sim_case},
    modes_ui::ModeUiAction,
    project_docs::sim_analysis,
    studio_shell::{SimStudioState, StudioId},
};
use fem::{SolverError, Tet10Mesh, TetMesh, Vec3};
use foundation::{
    json::{JsonValue as J, parse_json, to_json_canonical},
    sha256::sha256_hex,
};
use live_link::{LiveDocument, MaterialSpec};

struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "beam-evidence",
        ))
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type Map = BTreeMap<String, J>;
fn read(text: &str) -> Map {
    let J::Object(obj) = parse_json(text).unwrap() else {
        panic!("beam evidence must be an object")
    };
    obj
}
fn number(o: &Map, field: &str) -> f64 {
    o[field].as_f64().unwrap()
}

fn close(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "{actual} vs {expected}, tolerance {tol}"
    );
}

fn run(preset_idx: usize, check_mesh: bool) -> (Map, Map) {
    let files = Files::new();
    let mut db = AssetDb::new();
    let spec = SimCaseSpec {
        name: "line_test".into(),
        preset_idx,
        supported_strip: false,
        load_kn: 12.0,
        stiffness_gpa: 200.0,
        length_m: 2.0,
        check_mesh,
    };
    let report = run_sim_case(&spec, &files.0.join("case"), &mut db).unwrap();
    for artifact in [&report.manifest, &report.beam_solution, &report.profile_csv] {
        let bytes = fs::read(&artifact.path).unwrap();
        assert_eq!(sha256_hex(&bytes), artifact.sha256);
        assert_eq!(bytes.len() as u64, artifact.bytes);
        assert_eq!(&db.get_by_uri(&artifact.uri).unwrap().payload[..], &bytes);
    }
    let manifest = read(&fs::read_to_string(report.manifest.path).unwrap());
    let payload = fs::read_to_string(report.beam_solution.path).unwrap();
    assert_eq!(payload, report.beam_solution_json);
    assert_eq!(
        manifest["artifacts"]
            .get("beam_solution")
            .unwrap()
            .get("sha256")
            .unwrap()
            .as_str(),
        Some(sha256_hex(payload.as_bytes()).as_str())
    );
    let base = read(&payload);
    assert_eq!(manifest["safety_factor"], base["sf"]);
    assert_eq!(manifest["max_deflection_m"], base["max_abs_y_m"]);
    assert_eq!(manifest["check_mesh"].as_bool(), Some(check_mesh));
    (base, manifest)
}

fn same_evidence(base: &Map, manifest: &Map) {
    for key in [
        "solver",
        "element",
        "mesh_cells",
        "tets",
        "dofs",
        "support_model",
        "load_location",
        "loaded_mean_deflection_m",
        "peak_position_m",
        "max_von_mises_pa",
        "rms_von_mises_pa",
        "stress_recovery",
        "stress_verified",
        "safety_factor_verified",
        "safety_factor_basis",
        "mesh_convergence_status",
        "mesh_convergence_verified",
        "mesh_convergence_tol_pct",
        "refinement",
        "converged_max_von_mises_pa",
        "converged_sf",
        "beam_model",
        "beam_tip_deflection_mm",
        "beam_midspan_deflection_mm",
        "frequency_model",
        "natural_freq_hz",
    ] {
        assert_eq!(
            manifest.get(key),
            Some(&base[key]),
            "missing or inconsistent {key}"
        );
    }
    assert_eq!(manifest["result_mesh"].as_str(), Some("base"));
    assert_eq!(base["stress_verified"], J::Bool(false));
    assert_eq!(base["safety_factor_verified"], J::Bool(false));
    assert_eq!(
        base["safety_factor_basis"].as_str(),
        Some("yield_over_preview_peak")
    );
    close(
        number(base, "sf"),
        250.0e6 / number(base, "max_von_mises_pa"),
        1e-12,
    );
}

#[test]
fn unsupported_modal_reference_and_unchecked_stress_stay_unqualified_in_both_files() {
    let (base, manifest) = run(2, false);
    for key in [
        "natural_freq_hz",
        "beam_model",
        "frequency_model",
        "beam_tip_deflection_mm",
        "beam_midspan_deflection_mm",
        "refinement",
        "converged_max_von_mises_pa",
        "converged_sf",
    ] {
        assert_eq!(base[key], J::Null, "{key}");
    }
    assert_eq!(base["mesh_convergence_status"].as_str(), Some("unchecked"));
    same_evidence(&base, &manifest);
}

#[test]
fn a_line_load_refines_displacement_without_certifying_the_peak() {
    let (base, manifest) = run(1, true);
    let fine = base["refinement"].as_object().unwrap();
    // Pin and roller, concentrated midspan force. SI throughout, then mm.
    let inertia = 0.1 * 0.14_f64.powi(3) / 12.0;
    let mid_mm = 1000.0 * 12000.0 * 2.0_f64.powi(3) / (48.0 * 200e9 * inertia);
    close(number(&base, "beam_midspan_deflection_mm"), mid_mm, 1e-12);
    for (mesh, cells) in [(&base, [16, 2, 2]), (fine, [32, 4, 4])] {
        assert_eq!(mesh["mesh_cells"], J::Array(cells.map(J::Int).to_vec()));
        close(
            1000.0 * number(mesh, "loaded_mean_deflection_m"),
            mid_mm,
            0.05 * mid_mm,
        );
        for key in ["left_reaction_n", "right_reaction_n"] {
            close(
                mesh[key].as_array().unwrap()[1].as_f64().unwrap(),
                6000.0,
                1e-4,
            );
        }
    }
    for (field, delta) in [
        ("max_von_mises_pa", "peak_change_pct"),
        ("rms_von_mises_pa", "rms_change_pct"),
        ("max_abs_y_m", "max_y_change_pct"),
        ("loaded_mean_deflection_m", "loaded_mean_change_pct"),
    ] {
        let coarse = number(&base, field);
        close(
            number(fine, delta),
            (number(fine, field) - coarse) * 100.0 / coarse,
            1e-10,
        );
    }
    assert!(number(fine, "peak_change_pct") > 5.0);
    assert!(!fine["converged"].as_bool().unwrap());
    assert_eq!(
        base["mesh_convergence_status"].as_str(),
        Some("unconverged")
    );
    assert_eq!(base["converged_max_von_mises_pa"], J::Null);
    assert_eq!(base["converged_sf"], J::Null);
    assert_ne!(base["max_von_mises_pa"], fine["max_von_mises_pa"]);
    same_evidence(&base, &manifest);
}

#[test]
fn a_matching_revision_cannot_invent_a_verified_metric_or_change_the_base_solve() {
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    let result = execute_real_fem_solve(&mut sim, &mut doc).unwrap();
    let part = doc.verified_part("sim_cantilever").unwrap();
    let payload = &doc.db.get_by_uri(&result.asset_uri).unwrap().payload;
    verify_fem_export(part, payload).unwrap();
    let original = read(std::str::from_utf8(payload).unwrap());
    let mut accepted = Vec::new();
    for (key, fake) in [
        ("stress_verified", J::Bool(true)),
        ("safety_factor_verified", J::Bool(true)),
        ("safety_factor_basis", J::String("certified".into())),
        ("sf", J::Float(42.0)),
        ("natural_freq_hz", J::Null),
        ("stress_mpa", J::Float(0.0)),
        ("max_abs_y_m", J::Float(0.0)),
        ("max_von_mises_pa", J::Float(0.0)),
        ("tet_max_deflection_mm", J::Float(0.0)),
        (
            "mesh_cells",
            J::Array(vec![J::Int(16), J::Int(2), J::Null, J::Int(2)]),
        ),
    ] {
        let mut altered = original.clone();
        assert_ne!(altered.insert(key.into(), fake.clone()), Some(fake));
        let bytes = to_json_canonical(&J::Object(altered)).unwrap();
        if verify_fem_export(part, bytes.as_bytes()).is_ok() {
            accepted.push(key);
        }
    }
    assert!(
        accepted.is_empty(),
        "accepted inconsistent evidence in {accepted:?}"
    );
}

#[test]
fn finite_input_that_overflows_display_units_cannot_replace_the_saved_solve() {
    let mut sim = SimStudioState::default();
    let mut doc = LiveDocument::new();
    let solved = execute_real_fem_solve(&mut sim, &mut doc).unwrap();
    let before = sim.clone();
    let part = doc.verified_part("sim_cantilever").unwrap().clone();
    let saved = doc
        .db
        .get_by_uri(&solved.asset_uri)
        .unwrap()
        .payload
        .clone();
    sim.load_kn = f32::MAX;
    assert!(execute_real_fem_solve(&mut sim, &mut doc).is_err());
    assert_eq!(sim.max_stress_mpa, before.max_stress_mpa);
    assert_eq!(sim.solve_count, before.solve_count);
    assert_eq!(doc.verified_part("sim_cantilever").unwrap(), &part);
    assert_eq!(doc.db.get_by_uri(&solved.asset_uri).unwrap().payload, saved);
}

#[test]
fn singular_supports_a_failed_material_solve_and_an_old_load_cannot_publish() {
    let cfg = default_fem_config();
    let linear = TetMesh::structured_box(2.0, 0.14, 0.1, 2, 1, 1);
    let solid = Tet10Mesh::from_linear(&linear, &cfg).unwrap();
    let forces = [(2, Vec3::new(0.0, -12000.0, 0.0))];
    // Translation is fixed at one vertex, all three rigid rotations remain.
    let pin = [(0, 0.0), (1, 0.0), (2, 0.0)];
    for supports in [&[][..], &pin[..]] {
        assert!(matches!(
            solid.solve(200e9, 0.3, supports, &forces, &cfg),
            Err(SolverError::SingularSystem)
        ));
    }
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    let dims = [2.0, 0.14, 0.1];
    let mat = MaterialSpec::structural_steel();
    let previous = doc
        .publish_cad_part("girder", dims, mat.clone(), 8, 12)
        .unwrap();
    let good = execute_real_fem_solve_with_spec(&mut sim, &mut doc, "girder", dims, &mat).unwrap();
    let part = doc.verified_part("girder").unwrap().clone();
    let saved = doc.db.get_by_uri(&good.asset_uri).unwrap().payload.clone();
    let before = sim.clone();
    sim.load_kn = 7.0;
    let reason = check_cad_fem_mesh(&mut sim, &mut doc, &previous).unwrap_err();
    assert!(reason.contains("stale"), "{reason}");
    // Valid live material beyond the Tet10 solver's admissible Poisson range.
    let mut unsupported = mat;
    unsupported.poisson_ratio = 0.4995;
    unsupported.validate().unwrap();
    let reason =
        execute_real_fem_solve_with_spec(&mut sim, &mut doc, "candidate", dims, &unsupported)
            .unwrap_err();
    assert!(reason.contains("Tet10 solve failed"), "{reason}");
    assert!(doc.get_part("candidate").is_none());
    assert_eq!(doc.verified_part("girder").unwrap(), &part);
    assert_eq!(doc.db.get_by_uri(&good.asset_uri).unwrap().payload, saved);
    assert_eq!(sim.solve_count, before.solve_count);
    assert!(Arc::ptr_eq(
        sim.surface.as_ref().unwrap(),
        before.surface.as_ref().unwrap()
    ));
}

#[test]
fn cold_open_restores_authored_inputs_then_a_fresh_solve_reproduces_the_solid() {
    let files = Files::new();
    let path = files.0.join("beam.bssession");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    let uri = "sim://fem/beam_solution.json";
    assert!(app.workspace.context.doc.db.get_by_uri(uri).is_none());
    app.execute_mode_ui_action(ModeUiAction::SimAdjustLoad(4.0))
        .unwrap();
    app.execute_mode_ui_action(ModeUiAction::SimSolveAndPublish)
        .unwrap();
    let inputs = sim_analysis::capture(&app).unwrap().unwrap();
    let before = app.workspace.interactive.sim.clone();
    assert!(before.surface.is_some());
    assert_eq!(before.solver_label, "TET10 PREVIEW");
    let report = |a: &DesktopStudioApp| {
        let record = a.workspace.context.doc.db.get_by_uri(uri).unwrap();
        read(std::str::from_utf8(&record.payload).unwrap())
    };
    let first = report(&app);
    app.save_project_as(&path).unwrap();
    drop(app);
    let mut next = DesktopStudioApp::new_cpu_preview();
    next.open_project(&path).unwrap();
    assert_eq!(sim_analysis::capture(&next).unwrap().unwrap(), inputs);
    let restored = &next.workspace.interactive.sim;
    assert_eq!(restored.load_kn, 16.0);
    assert!(restored.surface.is_none() && restored.relative_stress.is_none());
    assert_eq!(restored.solver_label, "1D BEAM ANALYTIC");
    let inertia = 0.1 * 0.14_f64.powi(3) / 12.0;
    let tip_mm = 1000.0 * 16000.0 * 2.0_f64.powi(3) / (3.0 * 200e9 * inertia);
    close(f64::from(restored.max_deflection_mm), tip_mm, 1e-5);
    assert_ne!(before.max_deflection_mm, restored.max_deflection_mm);
    assert!(next.workspace.context.doc.db.get_by_uri(uri).is_none());
    next.select_studio(StudioId::SimAnalysis);
    next.execute_mode_ui_action(ModeUiAction::SimSolveAndPublish)
        .unwrap();
    let after = report(&next);
    for key in [
        "mesh_cells",
        "load_kn",
        "max_abs_y_m",
        "max_von_mises_pa",
        "sf",
        "stress_verified",
        "safety_factor_verified",
        "refinement",
        "support_model",
        "natural_freq_hz",
        "beam_tip_deflection_mm",
    ] {
        assert_eq!(first[key], after[key], "{key}");
    }
    assert_eq!(
        before.max_deflection_mm,
        next.workspace.interactive.sim.max_deflection_mm
    );
    assert_eq!(before.profile_y, next.workspace.interactive.sim.profile_y);
    assert_eq!(sim_analysis::capture(&next).unwrap().unwrap(), inputs);
}

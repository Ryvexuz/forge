//! Creating, editing, undoing and closing the open CAD part through `DesktopStudioApp`.
//!
//! These tests need the native OCCT library, except the ones that check its absence. Without it
//! they fail instead of passing without having checked anything.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use desktop_studio::DesktopStudioApp;
use desktop_studio::cad_authoring::approximate_fem_status;
use desktop_studio::cad_workspace::{
    ActiveCadPart, CadWorkspace, DeferredCadPart, OcctBrepPreset, is_occt_available,
};

/// Temporary folder, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "forge_cad_authoring_{label}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn app_with(preset: OcctBrepPreset) -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.create_cad_part(preset)
        .unwrap_or_else(|e| panic!("create {}: {e}", preset.name()));
    app
}

fn part(app: &DesktopStudioApp) -> &CadWorkspace {
    app.cad_workspace().expect("live CAD part")
}

fn volume(app: &DesktopStudioApp) -> f64 {
    part(app).mass_properties().expect("mass").volume_mm3
}

/// The STEP entities. The header is left out because it holds the time of writing.
fn step_data(app: &DesktopStudioApp) -> String {
    let step = part(app).export_step_ap214().expect("STEP export");
    let (_, data) = step.step_text.split_once("DATA;").expect("DATA section");
    data.to_owned()
}

fn value(app: &DesktopStudioApp, key: &str) -> f64 {
    app.cad_part_dimensions()
        .expect("dimensions")
        .into_iter()
        .find(|d| d.key == key)
        .unwrap_or_else(|| panic!("dimension {key}"))
        .value_mm
}

fn close_to(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * b.abs()
}

#[test]
fn every_preset_opens_and_each_dimension_can_be_edited_and_undone() {
    for preset in OcctBrepPreset::ALL {
        let mut app = app_with(preset);
        assert_eq!(part(&app).part_id(), preset.name());
        let dimensions = app.cad_part_dimensions().unwrap();
        assert!(dimensions.len() >= 3, "{}: {dimensions:?}", preset.name());
        let start = volume(&app);

        for dimension in &dimensions {
            let context = format!("{} {}", preset.name(), dimension.key);
            // Small enough to keep every fillet and hole buildable.
            let target = dimension.value_mm * 0.97;
            app.edit_cad_part_dimension(&dimension.key, target)
                .unwrap_or_else(|e| panic!("{context}: {e}"));
            assert_eq!(value(&app, &dimension.key), target, "{context}");
            assert!(!close_to(volume(&app), start), "{context}: same volume");
            assert!(app.mode_status.contains(&dimension.key), "{context}");

            app.undo_cad_part()
                .unwrap_or_else(|e| panic!("{context}: {e}"));
            assert_eq!(app.cad_part_dimensions().unwrap(), dimensions, "{context}");
            assert!(close_to(volume(&app), start), "{context}: undo volume");
        }
    }
}

#[test]
fn edited_size_changes_mass_and_step_output() {
    let mut app = app_with(OcctBrepPreset::ChamferedBlock);
    let (volume_before, step_before) = (volume(&app), step_data(&app));
    assert_eq!(step_before, step_data(&app), "STEP data is repeatable");

    let height = value(&app, "h");
    app.edit_cad_part_dimension("h", 2.0 * height).unwrap();

    // The chamfers run along the height, so the volume doubles with it.
    assert!(close_to(volume(&app), 2.0 * volume_before));
    let mass = part(&app).mass_properties().unwrap();
    assert!((mass.bbox_max[2] - mass.bbox_min[2] - 2.0 * height).abs() < 1e-3);
    assert_ne!(step_data(&app), step_before);
}

#[test]
fn undo_and_redo_restore_the_part_and_stop_at_its_creation() {
    let mut app = app_with(OcctBrepPreset::FlangedBracketBrep);
    let created = (volume(&app), step_data(&app));
    let error = app.undo_cad_part().unwrap_err();
    assert!(error.contains("nothing to undo"), "{error}");
    assert!(app.redo_cad_part().unwrap_err().contains("nothing to redo"));
    assert_eq!((volume(&app), step_data(&app)), created);

    let thickness = value(&app, "flange_t");
    app.edit_cad_part_dimension("flange_t", thickness + 5.0)
        .unwrap();
    let edited = (volume(&app), step_data(&app));
    app.edit_cad_part_dimension("hole_r", 3.0).unwrap();

    app.undo_cad_part().unwrap();
    assert_eq!((volume(&app), step_data(&app)), edited);
    app.undo_cad_part().unwrap();
    assert_eq!((volume(&app), step_data(&app)), created);
    assert!(!part(&app).can_undo() && part(&app).can_redo());

    // Setting the current value again is not an edit, so redo is still possible.
    app.edit_cad_part_dimension("flange_t", thickness).unwrap();
    app.redo_cad_part().unwrap();
    assert_eq!((volume(&app), step_data(&app)), edited);

    // A new edit replaces the undone one.
    app.edit_cad_part_dimension("bore_r", 5.0).unwrap();
    assert!(!part(&app).can_redo());
}

#[test]
fn failed_edit_leaves_the_part_and_its_history_unchanged() {
    let mut app = app_with(OcctBrepPreset::FlangedBracketBrep);
    let thickness = value(&app, "flange_t");
    app.edit_cad_part_dimension("flange_t", thickness + 5.0)
        .unwrap();
    app.undo_cad_part().unwrap();
    let digest = part(&app).state_digest().unwrap();
    let before = (volume(&app), step_data(&app));
    let status = app.mode_status.clone();

    for (key, value_mm) in [
        ("fillet_r", 500.0),
        // Holes this wide cut the corners off the flange.
        ("hole_r", 13.2),
        ("bore_r", 500.0),
        ("flange_w", 0.0),
        ("flange_w", -10.0),
        ("flange_w", f64::NAN),
        ("flange_w", f64::INFINITY),
        ("nonsense", 10.0),
        // The bore goes right through the part, so its depth does not drive anything.
        ("bore_depth", 10.0),
    ] {
        let error = app.edit_cad_part_dimension(key, value_mm).unwrap_err();
        assert!(error.contains(key), "{key}={value_mm}: {error}");
        assert_eq!(part(&app).state_digest().unwrap(), digest, "{key}");
        assert_eq!((volume(&app), step_data(&app)), before, "{key}={value_mm}");
        assert_eq!(app.mode_status, status, "{key}={value_mm}");
    }
    let error = app.edit_cad_part_dimension("nonsense", 10.0).unwrap_err();
    assert!(error.contains("flange_w, flange_d"), "{error}");
    app.redo_cad_part().expect("redo survives failed edits");
}

#[test]
fn shared_dimension_names_are_told_apart_by_feature() {
    let mut app = app_with(OcctBrepPreset::SteppedFlangedPlate);
    let error = app.edit_cad_part_dimension("w", 200.0).unwrap_err();
    assert!(error.contains("w@1") && error.contains("w@3"), "{error}");
    let flange = value(&app, "w@1");
    app.edit_cad_part_dimension("w@3", 100.0).unwrap();
    assert_eq!((value(&app, "w@1"), value(&app, "w@3")), (flange, 100.0));
}

#[test]
fn close_empties_the_studio_and_allows_a_new_part() {
    let mut app = app_with(OcctBrepPreset::ChamferedBlock);
    app.edit_cad_part_dimension("h", 50.0).unwrap();
    let error = app
        .create_cad_part(OcctBrepPreset::BossFlangedPlate)
        .unwrap_err();
    assert!(error.contains("occt_chamfered_block"), "{error}");
    assert_eq!(value(&app, "h"), 50.0, "the open part is kept");

    app.close_cad_part().unwrap();
    assert!(app.active_cad_part().is_none());
    assert!(app.mode_status.contains("(unsaved)"), "{}", app.mode_status);
    for error in [
        app.edit_cad_part_dimension("h", 10.0).unwrap_err(),
        app.undo_cad_part().unwrap_err(),
        app.redo_cad_part().unwrap_err(),
        app.close_cad_part().unwrap_err(),
        app.cad_part_dimensions().unwrap_err(),
    ] {
        assert_eq!(error, "no CAD part is open");
    }

    app.create_cad_part(OcctBrepPreset::BossFlangedPlate)
        .unwrap();
    assert!(!part(&app).can_undo(), "no history from the closed part");
}

#[test]
fn edits_and_undo_survive_saving_and_reopening() {
    let dir = Scratch::new("reopen");
    let project = dir.0.join("demo.bssession");
    let mut app = app_with(OcctBrepPreset::FilletedLBracket);
    let created = volume(&app);
    app.edit_cad_part_dimension("w", 200.0).unwrap();
    let edited = volume(&app);
    app.save_project_as(&project).expect("save project");

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.open_project(&project).expect("open project");
    assert!(close_to(volume(&reopened), edited));
    reopened.undo_cad_part().unwrap();
    assert!(close_to(volume(&reopened), created));
    assert!(reopened.undo_cad_part().is_err(), "stops at creation");

    app.close_cad_part().unwrap();
    assert_eq!(app.mode_status, "CAD closed occt_filleted_bracket");
}

#[test]
fn fem_status_line_says_approximate() {
    let dir = Scratch::new("fem");
    let mut app = app_with(OcctBrepPreset::ChamferedBlock);
    app.save_project_as(&dir.0.join("demo.bssession"))
        .expect("save project");
    let load = ["fix=z_min", "z_max=0:0:-200", "cells=8"];
    let reply = app.run_cad_part_fem("block", "steel", &load).expect("FEM");
    assert!(reply.contains("approx_peak_mpa="), "{reply}");
    // Narrow panels show 22 characters.
    let shown: String = app.mode_status.chars().take(22).collect();
    assert!(shown.contains("approximate"), "{}", app.mode_status);
    assert!(app.mode_status.contains("block"), "{}", app.mode_status);
}

#[test]
fn approximate_label_is_added_once() {
    let labelled = approximate_fem_status("Live CAD FEM arm: 10 tets, 0.1000 mm");
    assert_eq!(labelled, "approximate FEM arm: 10 tets, 0.1000 mm");
    assert_eq!(approximate_fem_status(&labelled), labelled);
}

/// The library is loaded once per process, so its absence needs a process of its own.
#[test]
fn missing_occt_is_refused_with_a_clear_message() {
    const PCAD: &str = "FORGE_TEST_CAD_AUTHORING_PCAD";
    if let Some(path) = std::env::var_os(PCAD) {
        assert!(!is_occt_available(), "OCCT must be disabled in the child");
        let mut app = DesktopStudioApp::new_cpu_preview();
        for preset in OcctBrepPreset::ALL {
            let error = app.create_cad_part(preset).unwrap_err();
            assert!(
                error.contains("requires the native OCCT library"),
                "{error}"
            );
            assert!(error.contains(preset.name()), "{error}");
            assert!(app.active_cad_part().is_none());
        }

        // A part from a project can be read and closed, but not changed.
        let text = fs::read_to_string(path).unwrap();
        let deferred = DeferredCadPart::from_pcad_str("block", None, &text, 0.1, 0.3).unwrap();
        app.set_active_cad_part(Some(ActiveCadPart::deferred(deferred)));
        let height = value(&app, "h");
        for error in [
            app.edit_cad_part_dimension("h", 10.0).unwrap_err(),
            app.undo_cad_part().unwrap_err(),
            app.redo_cad_part().unwrap_err(),
        ] {
            assert!(
                error.contains("requires the native OCCT library"),
                "{error}"
            );
        }
        assert_eq!(value(&app, "h"), height);
        app.close_cad_part().unwrap();
        println!("OCCT_ABSENT_REFUSED");
        return;
    }

    let dir = Scratch::new("no_occt");
    let path = dir.0.join("block.pcad");
    let app = app_with(OcctBrepPreset::ChamferedBlock);
    fs::write(&path, part(&app).save_pcad_string().unwrap()).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &crate::child_test::exact(
                module_path!(),
                "missing_occt_is_refused_with_a_clear_message",
            ),
            "--nocapture",
        ])
        .env(PCAD, &path)
        .env("FORGE_OCCT_DIR", "__disabled_occt__")
        .env("FORGE_OCCT_BRIDGE_DIR", "__disabled_occt_bridge__")
        .output()
        .expect("spawn OCCT-absent child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("OCCT_ABSENT_REFUSED"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

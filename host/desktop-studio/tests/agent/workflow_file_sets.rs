//! Publish real workflow products through the script paths and check the bytes after refusal.
use std::fs;
use std::path::{Path, PathBuf};

use agent_api::workflow_diff::WorkflowDiff;
use agent_api::workflow_manifest::{StudioKind, WORKFLOW_SCHEMA, WorkflowManifest, WorkflowStep};
use agent_api::workflow_runner::{StepStatus, WorkflowRunJournal};
use agent_api::workflow_schedule::{SchedulePlan, WORKFLOW_SCHEDULE_SCHEMA, WorkflowSchedule};
use agent_model::workflow_catalog::builtin_studio_catalog;
use agent_model::workflow_export::{ReportFormat, WorkflowExecutionReport};
use desktop_studio::DesktopStudioApp;
use foundation::sha256::sha256_hex;

struct Scratch(PathBuf);
impl Scratch {
    fn new(tag: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("forge products {tag}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn app(&self) -> DesktopStudioApp {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.save_project_as(&self.0.join("trial.bssession"))
            .unwrap();
        app
    }
    fn files(&self, name: &str) -> PathBuf {
        self.0.join("trial_artifacts").join(name)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn change(biome: &str, fail: bool) -> WorkflowManifest {
    let mut steps = vec![WorkflowStep {
        id: "edit".into(),
        studio: StudioKind::Dcc,
        verb: "set_biome".into(),
        args: vec![biome.into()],
        depends_on: vec![],
        produces: vec![],
    }];
    if fail {
        steps.push(WorkflowStep {
            id: "bake".into(),
            studio: StudioKind::ImageTexture,
            verb: "texture_pbr_bake".into(),
            args: vec!["panel".into(), "63".into()],
            depends_on: vec!["edit".into()],
            produces: vec![],
        });
    }
    WorkflowManifest {
        schema: WORKFLOW_SCHEMA.into(),
        name: format!("Apply {biome}"),
        description: None,
        steps,
    }
}

fn previous_temp(path: &Path) -> PathBuf {
    path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap().to_str().unwrap(),
        std::process::id()
    ))
}

fn marker(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::write(path.join("user.txt"), b"untouched").unwrap();
}

fn remove_marker(path: &Path) {
    assert_eq!(fs::read(path.join("user.txt")).unwrap(), b"untouched");
    fs::remove_file(path.join("user.txt")).unwrap();
    fs::remove_dir(path).unwrap();
}

#[test]
fn cached_run_schedule_and_diff_leave_occupied_pid_temps_alone() {
    let dir = Scratch::new("atomic");
    let mut app = dir.app();
    let manifest = dir.0.join("edit.json");
    let journal = dir.0.join("run.json");
    let schedule = dir.0.join("sweep.json");
    let plan = dir.files("schedules/sweep.plan.json");
    let diff = dir.files("reports/view.diff.json");
    fs::write(&manifest, change("forest", false).to_json()).unwrap();
    let mut base = change("${zone}", false);
    base.name = "Biomes".into();
    let sweep = WorkflowSchedule {
        schema: WORKFLOW_SCHEDULE_SCHEMA.into(),
        name: "Biomes".into(),
        base,
        matrix: [("zone".to_string(), vec!["volcanic".to_string()])].into(),
        max_parallel_per_wave: 1,
        artifact_policies: Default::default(),
    };
    fs::write(&schedule, sweep.to_json().unwrap()).unwrap();
    for path in [&journal, &plan, &diff] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(previous_temp(path), b"reserved").unwrap();
    }
    let script = format!(
        "workflow_run_cached \"{}\" \"{}\"\nworkflow_schedule \"{}\"\nworkflow_diff view \"{}\" \"{}\"",
        manifest.display(),
        journal.display(),
        schedule.display(),
        journal.display(),
        journal.display()
    );
    app.run_script_text(&script).unwrap();
    let run = WorkflowRunJournal::from_json_str(&fs::read_to_string(&journal).unwrap()).unwrap();
    assert_eq!(run.count(StepStatus::Succeeded), 1);
    assert_eq!(
        SchedulePlan::from_json(&fs::read_to_string(&plan).unwrap()).unwrap(),
        sweep.plan().unwrap()
    );
    assert!(
        WorkflowDiff::from_json_str(&fs::read_to_string(&diff).unwrap())
            .unwrap()
            .is_empty()
    );
    for path in [&journal, &plan, &diff] {
        assert_eq!(fs::read(previous_temp(path)).unwrap(), b"reserved");
    }
    assert_eq!(fs::read_dir(plan.parent().unwrap()).unwrap().count(), 2);
    assert_eq!(fs::read_dir(diff.parent().unwrap()).unwrap().count(), 2);
}

#[test]
fn report_conflicts_leave_fresh_and_existing_sets_untouched_then_retry_all_formats() {
    let dir = Scratch::new("reports");
    let mut app = dir.app();
    let manifest = dir.0.join("edit.json");
    let previous = change("forest", false);
    let next = change("volcanic", true);
    let report = WorkflowExecutionReport::generate(&next, None).unwrap();
    let reports = dir.files("reports");
    let paths = ["json", "md", "dot"].map(|ext| reports.join(format!("plan.report.{ext}")));
    let command = format!("workflow_report plan \"{}\"", manifest.display());
    fs::write(&manifest, next.to_json()).unwrap();
    marker(&paths[1]);
    assert!(app.run_script_text(&command).is_err());
    assert!(!paths[0].exists() && !paths[2].exists());
    remove_marker(&paths[1]);
    fs::write(&manifest, previous.to_json()).unwrap();
    app.run_script_text(&command).unwrap();
    let old = paths.each_ref().map(|p| fs::read(p).unwrap());
    fs::rename(&paths[2], dir.0.join("prior.dot")).unwrap();
    marker(&paths[2]);
    fs::write(&manifest, next.to_json()).unwrap();
    assert!(app.run_script_text(&command).is_err());
    assert_eq!(fs::read(&paths[0]).unwrap(), old[0]);
    assert_eq!(fs::read(&paths[1]).unwrap(), old[1]);
    assert_eq!(fs::read(dir.0.join("prior.dot")).unwrap(), old[2]);
    remove_marker(&paths[2]);
    let output = app.run_script_text(&command).unwrap();
    let digest = sha256_hex(report.render_json().as_bytes());
    assert!(
        output.queries[0]
            .1
            .contains(&format!("json_sha256={digest}"))
    );
    for (path, fmt) in paths.iter().zip([
        ReportFormat::Json,
        ReportFormat::Markdown,
        ReportFormat::Dot,
    ]) {
        assert_eq!(fs::read_to_string(path).unwrap(), report.render(fmt));
    }
    assert_eq!(fs::read_dir(&reports).unwrap().count(), 3);
}

#[test]
fn catalog_validation_and_optional_recipe_are_one_publication() {
    let dir = Scratch::new("catalog");
    let mut app = dir.app();
    let catalog = dir.files("catalog");
    let [spec, validation, recipe] =
        ["catalog", "validation", "workflow"].map(|key| catalog.join(format!("pack.{key}.json")));
    let command = "workflow_catalog pack cad_to_fem_and_bom";
    marker(&validation);
    assert!(app.run_script_text(command).is_err());
    assert!(!spec.exists() && !recipe.exists());
    remove_marker(&validation);
    fs::write(&spec, b"previous release").unwrap();
    fs::write(&validation, b"previous validation").unwrap();
    marker(&recipe);
    assert!(app.run_script_text(command).is_err());
    assert_eq!(fs::read(&spec).unwrap(), b"previous release");
    assert_eq!(fs::read(&validation).unwrap(), b"previous validation");
    remove_marker(&recipe);
    let reply = app.run_script_text(command).unwrap();
    let expected = builtin_studio_catalog();
    assert!(reply.queries[0].1.contains(&format!(
        "catalog_sha256={}",
        expected.sha256_hex().unwrap()
    )));
    assert_eq!(
        fs::read_to_string(&spec).unwrap(),
        expected.export_json().unwrap()
    );
    assert_eq!(
        fs::read_to_string(&validation).unwrap(),
        expected.validate().render_json()
    );
    let compiled = expected
        .compile_recipe_manifest("cad_to_fem_and_bom")
        .unwrap();
    assert_eq!(fs::read_to_string(&recipe).unwrap(), compiled.to_json());
    // With no requested recipe the prior manifest is outside this publication.
    let reply = app.run_script_text("workflow_catalog pack").unwrap();
    assert!(reply.queries[0].1.contains("manifest=;"));
    assert_eq!(fs::read_to_string(&recipe).unwrap(), compiled.to_json());
    assert_eq!(fs::read_dir(&catalog).unwrap().count(), 3);
}

#[cfg(any(unix, windows))]
#[test]
fn journal_persistence_failure_preserves_the_old_bytes_and_reports_live_edits() {
    let dir = Scratch::new("journal");
    let mut app = dir.app();
    let manifest = dir.0.join("edit.json");
    let folder = dir.0.join("saved journals");
    fs::create_dir(&folder).unwrap();
    let run = folder.join("prior run.json");
    let command = format!(
        "workflow_run_cached \"{}\" \"{}\"",
        manifest.display(),
        run.display()
    );
    fs::write(&manifest, change("alpine", false).to_json()).unwrap();
    app.run_script_text(&command).unwrap();
    let previous = fs::read(&run).unwrap();
    for (biome, fail) in [("forest", false), ("volcanic", true)] {
        fs::write(&manifest, change(biome, fail).to_json()).unwrap();
        #[cfg(unix)]
        let permissions = {
            use std::os::unix::fs::PermissionsExt;
            let original = folder.metadata().unwrap().permissions();
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
            original
        };
        #[cfg(windows)]
        let locked = {
            use std::os::windows::fs::OpenOptionsExt;
            // Readers may load the previous journal, replacement remains denied.
            fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&run)
                .unwrap()
        };
        let result = app.run_script_text(&command);
        #[cfg(unix)]
        fs::set_permissions(&folder, permissions).unwrap();
        #[cfg(windows)]
        drop(locked);
        let error = result.unwrap_err();
        assert_eq!(
            app.run_script_text("query biome").unwrap().queries[0].1,
            biome
        );
        assert_eq!(fs::read(&run).unwrap(), previous);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        assert!(
            error.contains("journal was not saved") && error.contains("steps were not rolled back"),
            "{error}"
        );
        assert_eq!(error.contains("step 'bake' failed"), fail, "{error}");
        assert!(error.contains("prior run.json"), "{error}");
    }
    let error = app.run_script_text(&command).unwrap_err();
    assert!(
        error.contains("step 'bake' failed") && !error.contains("journal was not saved"),
        "{error}"
    );
    let failed = WorkflowRunJournal::from_json_str(&fs::read_to_string(&run).unwrap()).unwrap();
    assert_eq!(failed.count(StepStatus::Succeeded), 1);
    assert_eq!(failed.count(StepStatus::Failed), 1);
}

#[test]
fn journal_accepts_existing_relative_parent_segments_and_requires_an_existing_parent() {
    let dir = Scratch::new("parents");
    let mut app = dir.app();
    let manifest = dir.0.join("edit.json");
    fs::write(&manifest, change("forest", false).to_json()).unwrap();
    fs::create_dir(dir.0.join("child folder")).unwrap();
    let journal = dir.0.join("child folder/../written.json");
    let command = format!(
        "workflow_run_cached \"{}\" \"{}\"",
        manifest.display(),
        journal.display()
    );
    app.run_script_text(&command).unwrap();
    let run =
        WorkflowRunJournal::from_json_str(&fs::read_to_string(dir.0.join("written.json")).unwrap())
            .unwrap();
    assert_eq!(run.count(StepStatus::Succeeded), 1);
    let missing = dir.0.join("missing/run.json");
    let command = format!(
        "workflow_run_cached \"{}\" \"{}\"",
        manifest.display(),
        missing.display()
    );
    let err = app.run_script_text(&command).unwrap_err();
    assert!(err.contains("journal was not saved"), "{err}");
    assert!(!dir.0.join("missing").exists());
}

#[cfg(unix)]
#[test]
fn journals_and_sets_refuse_linked_targets_and_leave_a_preplanted_temp_link_intact() {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("links");
    let mut app = dir.app();
    let manifest = dir.0.join("edit.json");
    let journal = dir.0.join("run.json");
    let unrelated = dir.0.join("unrelated.json");
    fs::write(&manifest, change("volcanic", false).to_json()).unwrap();
    fs::write(&unrelated, b"keep").unwrap();
    symlink(&unrelated, &journal).unwrap();
    let command = format!(
        "workflow_run_cached \"{}\" \"{}\"",
        manifest.display(),
        journal.display()
    );
    assert!(app.run_script_text(&command).is_err());
    assert!(fs::symlink_metadata(&journal).unwrap().is_symlink());
    fs::remove_file(&journal).unwrap();
    symlink(&unrelated, previous_temp(&journal)).unwrap();
    app.run_script_text(&command).unwrap();
    assert!(
        fs::symlink_metadata(previous_temp(&journal))
            .unwrap()
            .is_symlink()
    );
    let reports = dir.files("reports");
    fs::create_dir_all(&reports).unwrap();
    symlink(&unrelated, reports.join("plan.report.dot")).unwrap();
    let report = format!("workflow_report plan \"{}\"", manifest.display());
    assert!(app.run_script_text(&report).is_err());
    assert_eq!(fs::read_dir(&reports).unwrap().count(), 1);
    let outside = dir.0.join("external");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, dir.files("catalog")).unwrap();
    assert!(app.run_script_text("workflow_catalog plain").is_err());
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    assert_eq!(fs::read(unrelated).unwrap(), b"keep");
}

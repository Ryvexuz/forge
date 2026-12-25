//! Script cache hits, current DB payloads and on-disk policy checks are independent evidence.
use std::fs;
use std::path::{Path, PathBuf};

use agent_api::workflow_manifest::{StudioKind, WORKFLOW_SCHEMA, WorkflowManifest, WorkflowStep};
use agent_api::workflow_runner::{StepStatus, WorkflowRunJournal};
use agent_api::workflow_schedule::{
    ArtifactPolicy, ArtifactRequirement, SchedulePlan, WORKFLOW_SCHEDULE_SCHEMA, WorkflowSchedule,
};
use desktop_studio::{DesktopStudioApp, studio_shell::ScriptOutput};
use foundation::sha256::sha256_hex;

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("forge-cache-{tag}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("project")).unwrap();
        Self(path)
    }

    fn project(&self) -> PathBuf {
        self.0.join("project/empty.bssession")
    }
    fn artifacts(&self) -> PathBuf {
        self.0.join("project/empty_artifacts")
    }
    fn app(&self) -> DesktopStudioApp {
        let mut app = DesktopStudioApp::new_cpu_preview();
        if self.project().exists() {
            app.open_project(&self.project()).unwrap();
        } else {
            app.save_project_as(&self.project()).unwrap();
        }
        app
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn query<'a>(out: &'a ScriptOutput, verb: &str) -> &'a str {
    out.queries
        .iter()
        .find(|(key, _)| key == verb)
        .unwrap_or_else(|| panic!("{verb} missing: {out:?}"))
        .1
        .as_str()
}

fn field<'a>(reply: &'a str, key: &str) -> &'a str {
    reply
        .split(';')
        .filter_map(|p| p.split_once('='))
        .find_map(|(k, v)| (k == key).then_some(v))
        .unwrap_or_else(|| panic!("{key} missing: {reply}"))
}

fn journal(path: &Path) -> WorkflowRunJournal {
    WorkflowRunJournal::from_json_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn terrain(name: &str, cells: &str) -> WorkflowStep {
    WorkflowStep {
        id: name.into(),
        studio: StudioKind::Geo,
        verb: "geo_terrain".into(),
        args: vec![name.into(), cells.into()],
        depends_on: vec![],
        produces: vec![format!("geo://terrain/{name}/terrain.obj")],
    }
}

fn manifest(steps: Vec<WorkflowStep>) -> WorkflowManifest {
    WorkflowManifest {
        schema: WORKFLOW_SCHEMA.into(),
        name: "Evidence".into(),
        description: None,
        steps,
    }
}

const SOURCE_URI: &str = "dev://diagnostics/audit/sources/source.rs";
const NORTH_URI: &str = "geo://terrain/north/terrain.obj";
const BAKE_URI: &str = "texture://lookdev_pbr/panel/material_set.json";

fn chain(edge: &str) -> WorkflowManifest {
    let mut steps = vec![
        terrain("north", "17"),
        terrain("east", "17"),
        terrain("west", "17"),
        WorkflowStep {
            id: "audit".into(),
            studio: StudioKind::DevSelfHost,
            verb: "dev_diagnostics".into(),
            args: vec!["audit".into()],
            depends_on: vec![],
            produces: vec![SOURCE_URI.into()],
        },
    ];
    steps.push(WorkflowStep {
        id: "bake".into(),
        studio: StudioKind::ImageTexture,
        verb: "texture_pbr_bake".into(),
        args: vec!["panel".into(), edge.into()],
        depends_on: steps.iter().map(|s| s.id.clone()).collect(),
        produces: vec![BAKE_URI.into()],
    });
    manifest(steps)
}

fn counts(out: &ScriptOutput, expected: &[(&str, &str)]) {
    let reply = query(out, "workflow_run_cached");
    for &(key, value) in expected {
        assert_eq!(field(reply, key), value, "{key}: {reply}");
    }
    assert_eq!(field(reply, "cached_effects_restored"), "0");
    assert_eq!(field(reply, "cached_files_verified"), "0");
}

#[test]
fn four_hits_after_a_failed_run_do_not_restore_the_db_or_recreate_a_moved_file() {
    let dir = Scratch::new("resume");
    let source = dir.0.join("project/source.rs");
    let manifest = dir.0.join("chain.json");
    let run = dir.0.join("run.json");
    let cached = format!(
        "workflow_run_cached \"{}\" \"{}\"",
        manifest.display(),
        run.display()
    );
    let obj = dir.artifacts().join("geo/north_terrain.obj");
    let saved = dir.0.join("saved.obj");
    let original = b"fn first() {}\n";
    let changed = b"fn second() {} // TODO: revise\n";
    fs::write(&source, original).unwrap();
    fs::write(&manifest, chain("63").to_json()).unwrap();
    let mut first = dir.app();
    let empty = fs::read(dir.project()).unwrap();
    let err = first
        .run_script_text(&format!("{cached}\nproject_save"))
        .unwrap_err();
    assert!(err.contains("step 'bake' failed"), "{err}");
    let failed = journal(&run);
    assert_eq!(failed.count(StepStatus::Succeeded), 4);
    assert_eq!(failed.step("bake").unwrap().status, StepStatus::Failed);
    let db = &first.workspace.context.doc.db;
    assert_eq!(
        db.get_by_uri(SOURCE_URI).unwrap().payload.as_slice(),
        original
    );
    let bytes = fs::read(&obj).unwrap();
    assert_eq!(db.get_by_uri(NORTH_URI).unwrap().payload.as_slice(), bytes);
    assert_eq!(
        failed.step("north").unwrap().artifacts["geo/terrain/north/terrain.obj"],
        sha256_hex(&bytes)
    );
    assert_eq!(
        failed.step("audit").unwrap().artifacts["dev/diagnostics/audit/sources/source.rs"],
        sha256_hex(original)
    );
    drop(first);
    assert_eq!(fs::read(dir.project()).unwrap(), empty);

    // Resume explicitly from the unchanged empty project. Only the failed step needs work.
    let mut app = dir.app();
    fs::write(&manifest, chain("64").to_json()).unwrap();
    let resume = app.run_script_text(&cached).unwrap();
    let resumed = journal(&run);
    assert_eq!(resumed.count(StepStatus::Cached), 4);
    assert_eq!(resumed.count(StepStatus::Succeeded), 1);
    assert_eq!(resume.executed_commands, 2);
    assert_eq!(
        resume
            .queries
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>(),
        ["texture_pbr_bake", "workflow_run_cached"]
    );
    for step in chain("64").steps.iter().take(4) {
        let old = failed.step(&step.id).unwrap();
        let hit = resumed.step(&step.id).unwrap();
        assert_eq!(hit.status, StepStatus::Cached);
        assert_eq!(hit.summary, old.summary);
        assert_eq!(hit.artifacts, old.artifacts);
        assert!(
            app.workspace
                .context
                .doc
                .db
                .get_by_uri(&step.produces[0])
                .is_none()
        );
    }
    assert!(app.workspace.context.doc.db.get_by_uri(BAKE_URI).is_some());
    assert_eq!(fs::read(&obj).unwrap(), bytes);
    counts(
        &resume,
        &[
            ("ran", "1"),
            ("cached", "4"),
            ("cached_digests", "4"),
            ("cached_uris", "4"),
            ("cached_db_present", "0"),
            ("cached_db_matches", "0"),
        ],
    );

    // Establish two live, matching records. Move one output and edit the diagnostic source.
    app.run_script_text("geo_terrain north 17\ndev_diagnostics audit")
        .unwrap();
    let prior = fs::read(&run).unwrap();
    fs::rename(&obj, &saved).unwrap();
    fs::write(&source, changed).unwrap();
    assert_eq!(fs::read(&run).unwrap(), prior);
    let hit = app.run_script_text(&cached).unwrap();
    counts(
        &hit,
        &[
            ("ran", "0"),
            ("cached", "5"),
            ("cached_digests", "5"),
            ("cached_db_present", "3"),
            ("cached_db_matches", "3"),
        ],
    );
    assert_eq!(hit.executed_commands, 1);
    assert_eq!(hit.queries.len(), 1);
    assert!(!obj.exists());
    assert_eq!(fs::read(&saved).unwrap(), bytes);
    assert_eq!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(SOURCE_URI)
            .unwrap()
            .payload
            .as_slice(),
        original
    );
    assert_eq!(fs::read(&source).unwrap(), changed);

    // An explicit diagnostics call does read the change. The same URI now holds other bytes.
    let previous = fs::read(&run).unwrap();
    app.run_script_text("dev_diagnostics audit").unwrap();
    assert_eq!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(SOURCE_URI)
            .unwrap()
            .payload
            .as_slice(),
        changed
    );
    let hit = app.run_script_text(&cached).unwrap();
    counts(
        &hit,
        &[
            ("ran", "0"),
            ("cached", "5"),
            ("cached_db_present", "3"),
            ("cached_db_matches", "2"),
        ],
    );
    assert_eq!(fs::read(&run).unwrap(), previous);
    // Planning and reporting describe a workflow. Neither operation verifies its files.
    fs::copy(&manifest, dir.0.join("project/chain.json")).unwrap();
    let plan = app.run_script_text("workflow_inspect chain.json").unwrap();
    let inspection = query(&plan, "workflow_inspect");
    assert_eq!(field(inspection, "evidence"), "plan");
    assert_eq!(field(inspection, "ran"), "0");
    assert_eq!(field(inspection, "max_parallelism"), "4");
    for (basis, extra) in [
        ("plan", String::new()),
        ("journal", format!(" \"{}\"", run.display())),
    ] {
        let report = app
            .run_script_text(&format!(
                "workflow_report {basis} \"{}\"{extra}",
                manifest.display()
            ))
            .unwrap();
        let reply = query(&report, "workflow_report");
        assert_eq!(field(reply, "evidence"), basis);
        assert_eq!(field(reply, "workflow_files_verified"), "0");
        let json = fs::read(dir.artifacts().join(field(reply, "json"))).unwrap();
        assert_eq!(field(reply, "json_sha256"), sha256_hex(&json));
    }
    assert!(!obj.exists());
    assert_eq!(fs::read(dir.project()).unwrap(), empty);
}

#[test]
fn matrix_width_is_planned_and_verified_counts_real_policy_checks_after_steps() {
    let dir = Scratch::new("waves");
    let mut app = dir.app();
    let root = dir.artifacts();
    fs::create_dir_all(&root).unwrap();
    let policy = ArtifactPolicy::new(vec![
        ArtifactRequirement::new("geo/tile_${cells}_terrain.obj", 64, 8 * 1024 * 1024),
        ArtifactRequirement::new("seed_${cells}.bin", 4, 4).with_sha256(sha256_hex(b"seed")),
    ]);
    let mut step = terrain("tile_${cells}", "${cells}");
    step.id = "tile".into();
    let schedule = WorkflowSchedule {
        schema: WORKFLOW_SCHEDULE_SCHEMA.into(),
        name: "Terrain pair".into(),
        base: manifest(vec![step]),
        matrix: [("cells".into(), vec!["17".into(), "33".into()])].into(),
        max_parallel_per_wave: 2,
        artifact_policies: [("tile".into(), policy)].into(),
    };
    let file = dir.0.join("sweep.json");
    fs::write(&file, schedule.to_json().unwrap()).unwrap();
    for n in ["17", "33"] {
        fs::write(root.join(format!("seed_{n}.bin")), b"seed").unwrap();
    }
    let command = format!("workflow_schedule \"{}\"", file.display());
    let out = app.run_script_text(&command).unwrap();
    assert_eq!(out.executed_commands, 3);
    let reply = query(&out, "workflow_schedule");
    let plan =
        SchedulePlan::from_json(&fs::read_to_string(root.join(field(reply, "plan"))).unwrap())
            .unwrap();
    assert_eq!(plan, schedule.plan().unwrap());
    assert_eq!(plan.waves.len(), 1);
    assert_eq!(plan.waves[0].steps.len(), 2);
    let mut checked = 0u64;
    for (i, step) in plan.waves[0].steps.iter().enumerate() {
        let (verb, value) = &out.queries[i];
        assert_eq!(verb, &step.verb);
        assert_eq!(field(value, "mesh"), step.produces[0]);
        let obj = fs::read(root.join(format!("geo/{}_terrain.obj", step.args[0]))).unwrap();
        assert_eq!(field(value, "mesh_sha256"), sha256_hex(&obj));
        assert_eq!(
            app.workspace
                .context
                .doc
                .db
                .get_by_uri(&step.produces[0])
                .unwrap()
                .payload
                .as_slice(),
            obj
        );
        checked += obj.len() as u64 + 4;
    }
    assert_eq!(
        field(reply, "artifact_bytes").parse::<u64>().unwrap(),
        checked
    );
    for (key, value) in [
        ("ran", "2"),
        ("verified", "4"),
        ("execution", "sequential"),
        ("planned_width", "2"),
        ("verification", "after_each_step"),
    ] {
        assert_eq!(field(reply, key), value);
    }

    // A policy may cover a pre-existing file. A same-size change must fail its pinned digest.
    let first = &plan.waves[0].steps[0];
    let seed = format!("seed_{}.bin", first.args[1]);
    fs::write(root.join(&seed), b"evil").unwrap();
    let error = app.run_script_text(&command).unwrap_err();
    assert!(
        error.contains(&seed) && error.contains("SHA-256 mismatch"),
        "{error}"
    );
}

#[test]
fn cached_and_scheduled_execution_remain_script_only() {
    use agent_api::{PermissionScope, parse_json};
    use desktop_studio::agent_stdio::{AgentGrant, AgentStdioServer, POLICY_DENIED};
    use desktop_studio::agent_studio_tools::TOOL_RUN_VERB;
    let dir = Scratch::new("policy");
    let mut grant = AgentGrant {
        out_dir: Some(dir.0.clone()),
        ..AgentGrant::default()
    };
    grant.scopes.insert(PermissionScope::SceneMutate);
    let mut server = AgentStdioServer::new(grant, false);
    fs::write(dir.0.join("chain.json"), chain("64").to_json()).unwrap();
    for (verb, args) in [
        ("workflow_run_cached", r#"["chain.json","journal.json"]"#),
        ("workflow_schedule", r#"["schedule.json"]"#),
    ] {
        let request = format!(
            r#"{{"jsonrpc":"2.0","method":"{TOOL_RUN_VERB}","id":1,"params":{{"verb":"{verb}","args":{args}}}}}"#
        );
        let reply = server.handle_line(&request).unwrap();
        let parsed = parse_json(&reply).unwrap();
        assert_eq!(
            parsed.get("error").unwrap().get("code").unwrap().as_i64(),
            Some(POLICY_DENIED),
            "{reply}"
        );
    }
    assert_eq!(server.commands_used(), 0);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
}

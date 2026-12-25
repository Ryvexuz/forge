//! IW6-wire: cross-studio end-to-end run of the real `broadsword-studio` binary.
//!
//! 1. A bootstrap process creates an empty project in a fresh folder, beside
//!    two `forge.workflow.v1` manifests that chain the seven IW6 studio
//!    bridges and the asset-lineage report (listed out of order; the DAG
//!    decides the order). The first manifest bakes a texture at an invalid
//!    size.
//! 2. Process 1 runs the broken manifest with `workflow_run_cached`: it exits
//!    non-zero, but its journal records the four completed steps, the failed
//!    bake and the skipped dependents, and the project is not saved.
//! 3. Process 2 inspects the fixed manifest, resumes it from the journal
//!    (four cache hits, four steps run), diffs the two journals, exports a
//!    portable `AssetDb` bundle with a file written by a cached step, and
//!    saves the project.
//! 4. Process 3 reopens the project: the whole workflow is a cache hit, the
//!    bundle verifies and imports into the fresh asset DB, and its lineage
//!    matches the lineage process 2 recorded.
//! 5. Nested workflows, a tampered journal, a tampered bundle, unsafe paths
//!    and bad bridge arguments exit non-zero and leave the project unchanged.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_api::workflow_runner::{StepStatus, WorkflowRunJournal};
use foundation::json::parse_json;

const STUDIO_BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");

/// Fresh directory under the canonical temp dir, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let base = foundation::path::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = base.join(format!(
            "forge-iw6-wire-{tag}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn arg(&self, name: &str) -> String {
        self.path(name)
            .to_str()
            .expect("utf-8 temp path")
            .to_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_studio(dir: &Scratch, args: &[&str]) -> Output {
    Command::new(STUDIO_BIN)
        .current_dir(&dir.0)
        .args(args)
        .output()
        .expect("spawn broadsword-studio")
}

fn ok(out: &Output, context: &str) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{context}: status {:?}\nstdout={stdout}\nstderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

fn refused(out: &Output, context: &str, needle: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "{context}: expected a non-zero exit\nstdout={}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        stderr.contains(needle),
        "{context}: stderr lacks {needle:?}: {stderr}"
    );
}

/// Every value printed for `key` in `queries=[k=v,...]`, in order. Values
/// hold no commas.
fn queries<'a>(stdout: &'a str, key: &str) -> Vec<&'a str> {
    let start = stdout.find("queries=[").expect("queries=[...] in stdout") + "queries=[".len();
    let inside = &stdout[start..stdout.rfind(']').expect("closing ]")];
    let needle = format!("{key}=");
    inside
        .split(',')
        .filter_map(|item| item.strip_prefix(needle.as_str()))
        .collect()
}

fn query<'a>(stdout: &'a str, key: &str) -> &'a str {
    queries(stdout, key)
        .last()
        .copied()
        .unwrap_or_else(|| panic!("query {key:?} missing in:\n{stdout}"))
}

/// `k1=v1;k2=v2` fields of a reply.
fn field<'a>(reply: &'a str, key: &str) -> &'a str {
    reply
        .split(';')
        .find_map(|kv| kv.strip_prefix(key).and_then(|r| r.strip_prefix('=')))
        .unwrap_or_else(|| panic!("field {key:?} missing in {reply:?}"))
}

fn step(
    id: &str,
    studio: &str,
    verb: &str,
    args: &[&str],
    deps: &[&str],
    produces: &[&str],
) -> String {
    let list = |items: &[&str]| {
        let quoted: Vec<String> = items.iter().map(|s| format!("\"{s}\"")).collect();
        format!("[{}]", quoted.join(","))
    };
    format!(
        r#"{{"id":"{id}","studio":"{studio}","verb":"{verb}","args":{},"depends_on":{},"produces":{}}}"#,
        list(args),
        list(deps),
        list(produces)
    )
}

fn manifest(name: &str, steps: &[String]) -> String {
    format!(
        r#"{{"schema":"forge.workflow.v1","name":"{name}","description":"IW6 cross-studio chain","steps":[{}]}}"#,
        steps.join(",")
    )
}

/// The seven IW6 bridges plus the lineage report, listed out of dependency
/// order. `texture_size` is the PBR bake's texture edge.
fn cross_studio_steps(texture_size: &str) -> Vec<String> {
    vec![
        step(
            "lineage",
            "dev_self_host",
            "dev_asset_lineage",
            &["iw6_chain"],
            &["score", "servo"],
            &[],
        ),
        step(
            "score",
            "audio",
            "audio_game_cues",
            &["arena_mix"],
            &["level"],
            &[
                "audio://game_bridge/arena_mix/master.wav",
                "audio://game_bridge/arena_mix/cue_sheet.json",
            ],
        ),
        step(
            "level",
            "dcc",
            "dcc_game_bundle",
            &["arena", "30"],
            &["skin"],
            &["game://bundles/arena/bundle_manifest.json"],
        ),
        step(
            "skin",
            "image_texture",
            "texture_pbr_bake",
            &["panel", texture_size],
            &["terrain"],
            &["texture://lookdev_pbr/panel/material_set.json"],
        ),
        step(
            "terrain",
            "geo",
            "geo_terrain",
            &["alps", "17"],
            &[],
            &[
                "geo://terrain/alps/terrain.obj",
                "geo://terrain/alps/relief.png",
            ],
        ),
        step(
            "board",
            "eda",
            "eda_thermal",
            &["psu"],
            &[],
            &[
                "eda://thermal_bridge/psu/manifest.json",
                "eda://thermal_bridge/psu/thermal_heatmap.png",
            ],
        ),
        step(
            "housing",
            "cad",
            "cad_assembly_bom",
            &["housing"],
            &["board"],
            &[
                "cad://assembly_bom/housing/bom.csv",
                "cad://assembly_bom/housing/drawing.dxf",
            ],
        ),
        step(
            "servo",
            "sim_analysis",
            "sim_control_study",
            &["servo", "2.5", "1.5", "0.4"],
            &["housing"],
            &["sim://control_study/servo/telemetry.json"],
        ),
    ]
}

fn journal(path: &Path) -> WorkflowRunJournal {
    WorkflowRunJournal::from_json_str(&fs::read_to_string(path).unwrap()).expect("valid journal")
}

fn status(journal: &WorkflowRunJournal, id: &str) -> StepStatus {
    journal
        .step(id)
        .unwrap_or_else(|| panic!("step {id} missing"))
        .status
}

const UPSTREAM: [&str; 4] = ["terrain", "board", "housing", "servo"];
const DOWNSTREAM: [&str; 4] = ["skin", "level", "score", "lineage"];

#[test]
fn iw6_workflow_resumes_from_cache_and_portable_bundle_reopens_in_a_third_process() {
    let dir = Scratch::new("cross-studio");
    let project = dir.arg("iw6.bssession");
    let artifacts = dir.path("iw6_artifacts");

    // ---- Bootstrap: an empty project on disk for `--session` to open.
    fs::write(dir.path("init.bs"), format!("project_save_as {project}\n")).unwrap();
    ok(&run_studio(&dir, &["--script", "init.bs"]), "bootstrap");
    let saved_empty = fs::read(dir.path("iw6.bssession")).unwrap();

    fs::write(
        dir.path("chain_v1.json"),
        manifest("iw6 chain", &cross_studio_steps("63")),
    )
    .unwrap();
    fs::write(
        dir.path("chain.json"),
        manifest("iw6 chain", &cross_studio_steps("64")),
    )
    .unwrap();

    // ---- Process 1: the 63 px bake fails; the journal keeps the rest.
    fs::write(
        dir.path("broken.bs"),
        "workflow_run_cached chain_v1.json run.json\nproject_save\n",
    )
    .unwrap();
    let out1 = run_studio(&dir, &["--session", &project, "--script", "broken.bs"]);
    refused(&out1, "process 1 broken bake", "step 'skin' failed");
    assert_eq!(
        fs::read(dir.path("iw6.bssession")).unwrap(),
        saved_empty,
        "a failed workflow saved the project"
    );
    let failed = journal(&dir.path("run.json"));
    assert_eq!(failed.workflow_name, "iw6 chain");
    for id in UPSTREAM {
        assert_eq!(status(&failed, id), StepStatus::Succeeded, "{id}");
        assert!(!failed.step(id).unwrap().artifacts.is_empty(), "{id}");
    }
    assert_eq!(status(&failed, "skin"), StepStatus::Failed);
    for id in ["level", "score", "lineage"] {
        assert_eq!(status(&failed, id), StepStatus::Skipped, "{id}");
    }
    // Completed steps wrote their files under the project's artifact folder;
    // the failed bake wrote nothing.
    assert!(artifacts.join("geo/alps_terrain.obj").is_file());
    assert!(artifacts.join("eda/psu/manifest.json").is_file());
    assert!(artifacts.join("cad/housing.bom.csv").is_file());
    assert!(!artifacts.join("texture/panel").exists());
    fs::copy(dir.path("run.json"), dir.path("run_v1.json")).unwrap();

    // ---- Process 2: inspect, resume, diff, export a bundle, save.
    let script2 = "\
workflow_inspect chain.json
workflow_run_cached chain.json run.json
workflow_diff run_v1.json run.json
dev_asset_bundle_export iw6kit geo/alps_terrain.obj
set_audio_fx warm
project_save
query project
";
    fs::write(dir.path("author.bs"), script2).unwrap();
    let out2 = ok(
        &run_studio(&dir, &["--session", &project, "--script", "author.bs"]),
        "process 2 resume",
    );

    let plan = query(&out2, "workflow_inspect");
    assert_eq!(field(plan, "name"), "iw6 chain", "{plan}");
    assert_eq!(field(plan, "steps"), "8", "{plan}");
    assert_eq!(field(plan, "produced"), "11", "{plan}");
    assert_eq!(field(plan, "waves"), "5", "{plan}");
    assert_eq!(field(plan, "max_parallelism"), "2", "{plan}");
    assert_eq!(field(plan, "plan_sha256").len(), 64, "{plan}");
    let planned: Vec<&str> = field(plan, "order").split('|').collect();
    assert_eq!(planned.len(), 8, "{plan}");
    assert_eq!(planned.last(), Some(&"lineage"), "{plan}");

    let run = query(&out2, "workflow_run_cached");
    assert_eq!(field(run, "steps"), "8", "{run}");
    assert_eq!(field(run, "cached"), "4", "{run}");
    assert_eq!(field(run, "ran"), "4", "{run}");
    assert_eq!(field(run, "failed"), "0", "{run}");
    // Only the resumed bridges ran in this process, each once, in DAG order.
    for verb in [
        "geo_terrain",
        "eda_thermal",
        "cad_assembly_bom",
        "sim_control_study",
    ] {
        assert!(queries(&out2, verb).is_empty(), "{verb} re-ran: {out2}");
    }
    let order = [
        "texture_pbr_bake",
        "dcc_game_bundle",
        "audio_game_cues",
        "dev_asset_lineage",
    ];
    for verb in order {
        assert_eq!(queries(&out2, verb).len(), 1, "{verb}: {out2}");
    }
    let positions: Vec<usize> = order
        .iter()
        .map(|verb| out2.find(&format!("{verb}=")).unwrap())
        .collect();
    assert!(positions.windows(2).all(|w| w[0] < w[1]), "{out2}");

    let bake = query(&out2, "texture_pbr_bake");
    assert_eq!(field(bake, "maps"), "3", "{bake}");
    assert_eq!(field(bake, "size"), "64x64", "{bake}");
    let level = query(&out2, "dcc_game_bundle");
    assert_eq!(field(level, "bit_exact"), "true", "{level}");
    assert_eq!(field(level, "delta_verified"), "true", "{level}");
    assert_eq!(field(level, "ticks"), "30", "{level}");
    let score = query(&out2, "audio_game_cues");
    assert_eq!(field(score, "master_sha256").len(), 64, "{score}");

    // The lineage step sees the three bridges that ran in this process.
    let lineage = query(&out2, "dev_asset_lineage");
    assert_eq!(field(lineage, "cycle"), "false", "{lineage}");
    let lineage_assets: usize = field(lineage, "assets").parse().unwrap();
    let lineage_edges: usize = field(lineage, "edges").parse().unwrap();
    // Bake: 3 maps + manifest; bundle: 5 files; audio: master, 3 stems, cue sheet.
    assert!(lineage_assets >= 4 + 5 + 5, "{lineage}");
    assert!(lineage_edges > 0, "{lineage}");
    let report_text = fs::read_to_string(artifacts.join("lineage/iw6_chain.lineage.json")).unwrap();
    let report = parse_json(&report_text).expect("lineage report JSON");
    assert_eq!(
        report.get("schema").and_then(|v| v.as_str()),
        Some("broadsword.asset_lineage.v1")
    );
    assert!(artifacts.join("lineage/iw6_chain.lineage.dot").is_file());

    let resumed = journal(&dir.path("run.json"));
    for id in UPSTREAM {
        assert_eq!(status(&resumed, id), StepStatus::Cached, "{id}");
        assert_eq!(
            resumed.step(id).unwrap().artifacts,
            failed.step(id).unwrap().artifacts,
            "{id}"
        );
    }
    for id in DOWNSTREAM {
        assert_eq!(status(&resumed, id), StepStatus::Succeeded, "{id}");
    }

    let diff = query(&out2, "workflow_diff");
    assert_eq!(field(diff, "manifest_changed"), "true", "{diff}");
    assert_eq!(field(diff, "added"), "", "{diff}");
    assert_eq!(field(diff, "removed"), "", "{diff}");
    let mut changed: Vec<&str> = field(diff, "changed").split('|').collect();
    changed.sort_unstable();
    let mut expected_changed: Vec<&str> = UPSTREAM.iter().chain(&DOWNSTREAM).copied().collect();
    expected_changed.sort_unstable();
    // Upstream steps change status (succeeded -> cached), downstream ones run.
    assert_eq!(changed, expected_changed, "{diff}");
    // The bake's arguments changed its key; its dependents had no key while
    // they were skipped.
    assert_eq!(field(diff, "key_changes"), "4", "{diff}");
    assert_eq!(field(diff, "cache_hits_before"), "0", "{diff}");
    assert_eq!(field(diff, "cache_hits_after"), "4", "{diff}");
    assert_eq!(field(diff, "cache_hit_delta"), "4", "{diff}");
    assert_eq!(field(diff, "empty"), "false", "{diff}");

    let export = query(&out2, "dev_asset_bundle_export");
    assert_eq!(
        field(export, "assets"),
        lineage_assets.to_string(),
        "{export}"
    );
    assert_eq!(
        field(export, "edges"),
        lineage_edges.to_string(),
        "{export}"
    );
    assert_eq!(field(export, "artifacts"), "1", "{export}");
    assert_eq!(field(export, "store"), "true", "{export}");
    let bundle_sha = field(export, "manifest_sha256");
    assert_eq!(bundle_sha.len(), 64, "{export}");
    assert!(
        artifacts
            .join("bundles/iw6kit/bundle_manifest.json")
            .is_file()
    );
    assert_eq!(field(query(&out2, "project"), "unsaved"), "", "{out2}");
    let saved = fs::read(dir.path("iw6.bssession")).unwrap();
    assert_ne!(saved, saved_empty, "process 2 did not save");

    // ---- Process 3: reopen; everything is cached and the bundle imports.
    let script3 = "\
workflow_run_cached chain.json run.json
dev_asset_bundle_import iw6kit
dev_asset_lineage reopened
query audio_fx
query project
";
    fs::write(dir.path("reopen.bs"), script3).unwrap();
    let out3 = ok(
        &run_studio(&dir, &["--session", &project, "--script", "reopen.bs"]),
        "process 3 reopen",
    );
    let rerun = query(&out3, "workflow_run_cached");
    assert_eq!(field(rerun, "cached"), "8", "{rerun}");
    assert_eq!(field(rerun, "ran"), "0", "{rerun}");
    assert_eq!(
        field(rerun, "manifest_sha256"),
        field(run, "manifest_sha256")
    );
    let import = query(&out3, "dev_asset_bundle_import");
    assert_eq!(
        field(import, "assets"),
        lineage_assets.to_string(),
        "{import}"
    );
    assert_eq!(
        field(import, "edges"),
        lineage_edges.to_string(),
        "{import}"
    );
    assert_eq!(field(import, "artifacts"), "1", "{import}");
    assert_eq!(field(import, "store_clean"), "true", "{import}");
    assert_eq!(field(import, "manifest_sha256"), bundle_sha, "{import}");
    assert_eq!(
        fs::read(artifacts.join("imported/iw6kit/geo/alps_terrain.obj")).unwrap(),
        fs::read(artifacts.join("geo/alps_terrain.obj")).unwrap()
    );
    let reopened = query(&out3, "dev_asset_lineage");
    assert_eq!(
        field(reopened, "assets"),
        field(lineage, "assets"),
        "{reopened}"
    );
    assert_eq!(
        field(reopened, "edges"),
        field(lineage, "edges"),
        "{reopened}"
    );
    assert_eq!(
        field(reopened, "studios"),
        field(lineage, "studios"),
        "{reopened}"
    );
    assert_eq!(query(&out3, "audio_fx"), "warm", "{out3}");
    assert_eq!(field(query(&out3, "project"), "unsaved"), "", "{out3}");
    assert_eq!(fs::read(dir.path("iw6.bssession")).unwrap(), saved);
    let final_journal = journal(&dir.path("run.json"));
    assert!(
        final_journal
            .steps
            .iter()
            .all(|s| s.status == StepStatus::Cached)
    );

    // ---- Bad input fails closed before the save line runs.
    let nested = manifest(
        "nested",
        &[step(
            "again",
            "dev_self_host",
            "workflow_run_cached",
            &["chain.json", "run.json"],
            &[],
            &[],
        )],
    );
    fs::write(dir.path("nested.json"), nested).unwrap();
    let tampered = fs::read_to_string(dir.path("run.json")).unwrap().replacen(
        "\"iw6 chain\"",
        "\"iw6 chaim\"",
        1,
    );
    fs::write(dir.path("tampered.json"), tampered).unwrap();
    // A corrupt payload in a copy of the bundle.
    let bad_bundle = artifacts.join("bundles/badkit");
    copy_dir(&artifacts.join("bundles/iw6kit"), &bad_bundle);
    let payload = fs::read_dir(bad_bundle.join("payloads"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.is_file())
        .expect("a payload file");
    let mut bytes = fs::read(&payload).unwrap();
    bytes[0] ^= 0xff;
    fs::write(&payload, bytes).unwrap();

    for (context, line, needle) in [
        (
            "nested workflow",
            "workflow_run_cached nested.json nested.run.json",
            "may not nest workflow_run_cached",
        ),
        (
            "nested via workflow_run",
            "workflow_run nested.json",
            "may not nest workflow_run_cached",
        ),
        (
            "tampered journal",
            "workflow_run_cached chain.json tampered.json",
            "journal",
        ),
        (
            "tampered journal diff",
            "workflow_diff run_v1.json tampered.json",
            "journal",
        ),
        (
            "tampered bundle",
            "dev_asset_bundle_import badkit",
            "hash mismatch",
        ),
        (
            "missing bundle",
            "dev_asset_bundle_import nope",
            "no exported bundle 'bundles/nope'",
        ),
        (
            "unsafe inspect path",
            "workflow_inspect ../chain.json",
            "workflow:",
        ),
        ("traversal name", "texture_pbr_bake ../evil 64", "bad name"),
        ("bad gain", "sim_control_study servo fast 1 1", "bad kp"),
        ("bad usage", "eda_thermal", "usage: eda_thermal"),
    ] {
        let script = format!("{line}\nset_audio_fx lowpass\nproject_save\n");
        fs::write(dir.path("bad.bs"), script).unwrap();
        let out = run_studio(&dir, &["--session", &project, "--script", "bad.bs"]);
        refused(&out, context, needle);
        assert_eq!(
            fs::read(dir.path("iw6.bssession")).unwrap(),
            saved,
            "{context} changed the saved project"
        );
    }
    assert!(!dir.path("nested.run.json").exists());
    assert!(!artifacts.join("imported/badkit/geo").exists());
    assert!(!artifacts.join("imported/nope").exists());
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

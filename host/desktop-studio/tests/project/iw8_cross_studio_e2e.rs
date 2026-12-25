//! IW8-wire: cross-studio end-to-end run of the real `broadsword-studio` binary.
//!
//! 1. A bootstrap process creates an empty project in a fresh folder, beside
//!    two versions of a `forge.workflow.v1` manifest that chains two IW8
//!    bridges through their namespaced aliases.
//! 2. Process 1 runs all eight IW8 bridge verbs, inspects and runs the first
//!    manifest, and exports the capability catalog with one compiled recipe,
//!    then saves the project. The test decodes the PNGs and parses the JSON,
//!    CSV, PPM, WAV, OBJ, glTF and G-code files written.
//! 3. Process 2 resumes the second manifest from the first journal, runs the
//!    recipe the catalog compiled, and grades saved runs with `workflow_diff`.
//! 4. Nested `workflow_*` steps under every workflow runner, unsafe names,
//!    tampered runs, unknown recipes and bad arguments exit non-zero and leave
//!    the saved project unchanged.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_api::workflow_diff::{DiffSeverity, RunSnapshot, WorkflowDiff};
use agent_api::workflow_manifest::WorkflowManifest;
use agent_api::workflow_runner::{StepStatus, WorkflowRunJournal};
use agent_model::workflow_catalog::{WorkflowCatalog, builtin_studio_catalog};
use foundation::json::{JsonValue, parse_json};
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png_raw;

const STUDIO_BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");

/// Refusal cases that run at the same time.
const REFUSAL_WORKERS: usize = 4;

/// Fresh directory under the canonical temp dir, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        // `fs::canonicalize` returns a `\\?\` verbatim path on Windows, where
        // `/` is not a separator; keep the plain temp dir there.
        let base = if cfg!(windows) {
            std::env::temp_dir()
        } else {
            fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir())
        };
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = base.join(format!(
            "forge-iw8-wire-{tag}-{}-{stamp}",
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

/// `root` joined with the `/`-separated relative path `rel` one segment at a
/// time, so the result uses native separators on every platform.
fn artifact(root: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .filter(|s| !s.is_empty())
        .fold(root.to_path_buf(), |p, s| p.join(s))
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

fn list(items: &[&str]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| format!("\"{s}\"")).collect();
    format!("[{}]", quoted.join(","))
}

fn step(
    id: &str,
    studio: &str,
    verb: &str,
    args: &[&str],
    deps: &[&str],
    produces: &[&str],
) -> String {
    format!(
        r#"{{"id":"{id}","studio":"{studio}","verb":"{verb}","args":{},"depends_on":{},"produces":{}}}"#,
        list(args),
        list(deps),
        list(produces)
    )
}

fn manifest(name: &str, steps: &[String]) -> String {
    format!(
        r#"{{"schema":"forge.workflow.v1","name":"{name}","description":"IW8 cross-studio chain","steps":[{}]}}"#,
        steps.join(",")
    )
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn json(path: &Path) -> JsonValue {
    parse_json(&read_text(path)).unwrap_or_else(|e| panic!("{} is not JSON: {e:?}", path.display()))
}

fn png_size(path: &Path) -> (u32, u32) {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let png = decode_png_raw(&bytes, &DecodeLimits::standard_4k())
        .unwrap_or_else(|e| panic!("{} is not a PNG: {e:?}", path.display()));
    assert!(png.width > 0 && png.height > 0, "{}", path.display());
    (png.width, png.height)
}

fn assert_wav(path: &Path) {
    let bytes = fs::read(path).unwrap();
    assert!(bytes.len() > 44, "{} too short", path.display());
    assert_eq!(&bytes[0..4], b"RIFF", "{}", path.display());
    assert_eq!(&bytes[8..12], b"WAVE", "{}", path.display());
}

/// Every non-directory below `root`; empty when `root` does not exist.
fn files_below(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            } else {
                files.push(entry.path());
            }
        }
    }
    files
}

/// The `schema` string of a JSON artifact.
fn schema(path: &Path) -> String {
    json(path)
        .get("schema")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("{} has no schema", path.display()))
        .to_owned()
}

/// A crash IO run of `steps` output steps, then a terrain relief.
fn chain(steps: &str) -> String {
    manifest(
        "iw8 chain",
        &[
            step(
                "relief",
                "geo",
                "geo_relief_cam",
                &["chain_relief"],
                &[],
                &["cam://gis_terrain/chain_relief/chain_relief.nc"],
            ),
            step(
                "impact",
                "sim_analysis",
                "sim_crash_io",
                &["chain_impact", steps],
                &["relief"],
                &["physics://crash_io/chain_impact/chain_impact.rpl"],
            ),
        ],
    )
}

fn journal(path: &Path) -> WorkflowRunJournal {
    WorkflowRunJournal::from_json_str(&read_text(path)).expect("journal")
}

#[test]
fn iw8_bridges_diff_and_catalog_run_through_the_real_binary() {
    let dir = Scratch::new("cross-studio");
    let project = dir.arg("iw8.bssession");
    let artifacts = dir.path("iw8_artifacts");
    let at = |reply: &str, key: &str| artifact(&artifacts, field(reply, key));

    // ---- Bootstrap: an empty project and the manifests beside it.
    fs::write(dir.path("init.bs"), format!("project_save_as {project}\n")).unwrap();
    ok(&run_studio(&dir, &["--script", "init.bs"]), "bootstrap");
    assert!(dir.path("iw8.bssession").is_file());
    fs::write(dir.path("chain_a.json"), chain("20")).unwrap();
    fs::write(dir.path("chain_b.json"), chain("30")).unwrap();

    // ---- Process 1: every bridge, a cached run and the catalog.
    let script = "\
destruction_fracture_bridge wall 35
fluid_sim_bridge plume fire
adaptive_render_bridge tiles 700
crash_race_bridge sprint 2
crash_io_bridge lattice 24
sculpt_path_tracer_bridge bust 3
gis_cam_bridge relief 1.25
daw_mixdown_bridge song -18
workflow_inspect chain_a.json
workflow_run_cached chain_a.json run_a.json
workflow_catalog studio cad_to_fem_and_bom
workflow_catalog plain
project_save
";
    fs::write(dir.path("author.bs"), script).unwrap();
    let out = ok(
        &run_studio(&dir, &["--session", &project, "--script", "author.bs"]),
        "process 1",
    );

    // Destruction: fracture report, preview PNG, manifest.
    let wall = query(&out, "destruction_fracture_bridge");
    assert_eq!(field(wall, "report"), "fracture/wall/wall_fracture.json");
    assert_eq!(field(wall, "fractured"), "true", "{wall}");
    assert_eq!(field(wall, "chunks"), "8", "{wall}");
    assert_eq!(
        schema(&at(wall, "report")),
        "forge.destruction_fracture.report.v1"
    );
    assert_eq!(png_size(&at(wall, "preview")), (512, 256));
    json(&at(wall, "manifest"));

    // Fluid: PPM volume render, preview PNG, metrics and manifest.
    let plume = query(&out, "fluid_sim_bridge");
    assert_eq!(field(plume, "mode"), "fire_plume", "{plume}");
    assert!(fs::read(at(plume, "volume")).unwrap().starts_with(b"P6"));
    png_size(&at(plume, "preview"));
    assert_eq!(schema(&at(plume, "metrics")), "forge.fluid_sim_bridge.v1");
    json(&at(plume, "manifest"));

    // Adaptive render: the triangle budget argument holds.
    let tiles = query(&out, "adaptive_render_bridge");
    assert_eq!(field(tiles, "triangle_budget"), "700", "{tiles}");
    assert!(
        field(tiles, "budgeted_triangles").parse::<u64>().unwrap() <= 700,
        "{tiles}"
    );
    assert_eq!(png_size(&at(tiles, "preview")), (96, 64));
    assert_eq!(
        schema(&at(tiles, "telemetry")),
        "forge.adaptive_render_telemetry.v1"
    );
    json(&at(tiles, "manifest"));

    // Crash race: telemetry, summary PNG and a byte-exact replay.
    let race = query(&out, "crash_race_bridge");
    assert_eq!(field(race, "replay_exact"), "true", "{race}");
    assert_eq!(field(race, "standings").split('|').count(), 4, "{race}");
    assert_eq!(field(race, "incidents"), "2", "{race}");
    assert_eq!(
        schema(&at(race, "telemetry")),
        "forge.crash_race.telemetry.v1"
    );
    png_size(&at(race, "summary"));
    json(&at(race, "manifest"));

    // Crash IO: BSN, replay, trajectory CSV, glTF and bit-exact round trips.
    let lattice = query(&out, "crash_io_bridge");
    assert_eq!(field(lattice, "samples"), "25", "{lattice}");
    assert_eq!(field(lattice, "sim_exact"), "true", "{lattice}");
    assert_eq!(field(lattice, "bsn_exact"), "true", "{lattice}");
    assert!(read_text(&at(lattice, "bsn")).starts_with("bsn "));
    assert!(!read_text(&at(lattice, "replay")).is_empty());
    assert!(read_text(&at(lattice, "trajectory")).lines().count() > 25);
    assert!(json(&at(lattice, "gltf")).get("asset").is_some());
    assert_eq!(
        schema(&at(lattice, "verification")),
        "forge.crash_io.verification.v1"
    );

    // Sculpt: OBJ mesh, beauty and contact sheet PNGs (three angles, 2 x 2).
    let bust = query(&out, "sculpt_path_tracer_bridge");
    assert_eq!(field(bust, "angles"), "3", "{bust}");
    let mesh = read_text(&at(bust, "mesh"));
    let faces = mesh.lines().filter(|l| l.starts_with("f ")).count();
    assert_eq!(field(bust, "triangles"), faces.to_string(), "{bust}");
    png_size(&at(bust, "beauty"));
    let (w, h) = png_size(&at(bust, "sheet"));
    assert_eq!(field(bust, "size"), format!("{w}x{h}"), "{bust}");
    json(&at(bust, "metadata"));

    // GIS -> CAM: G-code without gouges or rapid crashes.
    let relief = query(&out, "gis_cam_bridge");
    assert_eq!(field(relief, "gouges"), "0", "{relief}");
    assert_eq!(field(relief, "rapid_crashes"), "0", "{relief}");
    let gcode = read_text(&at(relief, "gcode"));
    assert!(gcode.lines().any(|l| l.contains("G1")), "no feed moves");
    json(&at(relief, "elevation"));
    json(&at(relief, "toolpath"));

    // DAW mixdown: WAV master at the requested loudness.
    let song = query(&out, "daw_mixdown_bridge");
    let lufs: f64 = field(song, "lufs").parse().unwrap();
    assert!((lufs + 18.0).abs() <= 0.2, "{song}");
    assert_eq!(field(song, "clipped"), "0", "{song}");
    assert_wav(&at(song, "master"));
    assert_eq!(schema(&at(song, "report")), "forge.daw.mixdown_report.v1");

    // The aliases pass the strict verb policy and reach the same bridges.
    assert_eq!(field(query(&out, "workflow_inspect"), "steps"), "2");
    assert_eq!(field(query(&out, "workflow_run_cached"), "ran"), "2");
    assert_eq!(field(query(&out, "sim_crash_io"), "samples"), "21");
    assert_eq!(field(query(&out, "geo_relief_cam"), "gouges"), "0");

    // Catalog: canonical JSON that reimports, its report and a manifest.
    let catalogs = queries(&out, "workflow_catalog");
    let builtin = builtin_studio_catalog();
    let studio = catalogs[0];
    assert_eq!(field(studio, "json"), "catalog/studio.catalog.json");
    let exported = WorkflowCatalog::import_json(&read_text(&at(studio, "json"))).unwrap();
    assert_eq!(exported, builtin.canonicalized());
    assert_eq!(
        field(studio, "catalog_sha256"),
        builtin.sha256_hex().unwrap()
    );
    assert_eq!(
        json(&at(studio, "validation")).get("valid"),
        Some(&JsonValue::Bool(true))
    );
    let recipe = WorkflowManifest::from_path(&at(studio, "manifest")).unwrap();
    assert_eq!(field(studio, "steps"), recipe.steps.len().to_string());
    assert_eq!(field(catalogs[1], "manifest"), "", "{}", catalogs[1]);
    assert!(!artifact(&artifacts, "catalog/plain.workflow.json").exists());

    // ---- Saved runs for process 2: the first journal to resume from, and
    // snapshots of it with a metric and with a step missing.
    fs::copy(dir.path("run_a.json"), dir.path("run_b.json")).unwrap();
    let first = journal(&dir.path("run_a.json"));
    let snapshot = |id: &str, frame_ms: f64| {
        let metrics = BTreeMap::from([("frame_ms".to_owned(), frame_ms)]);
        RunSnapshot::from_journal(id, &first, metrics).unwrap()
    };
    let base = snapshot("base", 8.0);
    fs::write(dir.path("base.json"), base.to_json().unwrap()).unwrap();
    let mut short = snapshot("short", 9.5);
    short.steps.retain(|s| s.id != "impact");
    fs::write(dir.path("short.json"), short.to_json().unwrap()).unwrap();

    // ---- Process 2: resume, run the compiled recipe, diff.
    let script = "\
workflow_run_cached chain_b.json run_b.json
workflow_run iw8_artifacts/catalog/studio.workflow.json
workflow_diff same run_a.json run_a.json
workflow_diff edit run_a.json run_b.json
workflow_diff loss base.json short.json
workflow_diff run_a.json run_b.json
project_save
";
    fs::write(dir.path("resume.bs"), script).unwrap();
    let out = ok(
        &run_studio(&dir, &["--session", &project, "--script", "resume.bs"]),
        "process 2",
    );
    let saved = fs::read(dir.path("iw8.bssession")).unwrap();

    let run = query(&out, "workflow_run_cached");
    assert_eq!(field(run, "ran"), "1", "{run}");
    assert_eq!(field(run, "cached"), "1", "{run}");
    let second = journal(&dir.path("run_b.json"));
    assert_eq!(second.step("relief").unwrap().status, StepStatus::Cached);
    assert_eq!(second.step("impact").unwrap().status, StepStatus::Succeeded);
    let ran = query(&out, "workflow_run");
    assert_eq!(field(ran, "steps"), recipe.steps.len().to_string(), "{ran}");

    let diffs = queries(&out, "workflow_diff");
    assert_eq!(diffs.len(), 4);
    let load = |reply: &str| WorkflowDiff::from_json_str(&read_text(&at(reply, "json"))).unwrap();
    assert_eq!(field(diffs[0], "empty"), "true", "{}", diffs[0]);
    assert_eq!(field(diffs[0], "severity"), "equivalent", "{}", diffs[0]);
    assert!(load(diffs[0]).is_empty());

    // More crash steps: a new cache key and new replay bytes, nothing lost.
    let edit = load(diffs[1]);
    assert_eq!(field(diffs[1], "json"), "reports/edit.diff.json");
    assert_eq!(field(diffs[1], "regressions"), "0", "{}", diffs[1]);
    assert_eq!(field(diffs[1], "manifest_changed"), "true", "{}", diffs[1]);
    assert_eq!(edit.before_run_id, "run_a");
    assert_eq!(edit.after_run_id, "run_b");
    let changed: Vec<&str> = edit.artifacts.iter().map(|a| a.step_id.as_str()).collect();
    assert_eq!(changed, ["impact"], "{edit:?}");
    assert_eq!(edit.severity(), DiffSeverity::Warning);

    // A lost step is a regression; the diff is still written.
    let loss = load(diffs[2]);
    assert_eq!(field(diffs[2], "severity"), "regression", "{}", diffs[2]);
    assert!(loss.has_regressions());
    assert_eq!(loss.metrics.len(), 1);
    assert_eq!(loss.metrics[0].delta(), Some(1.5));
    // Without a name the IW6 journal summary still answers.
    assert_eq!(field(diffs[3], "changed"), "impact|relief", "{}", diffs[3]);

    // ---- Refusals: nested workflows, unsafe input, bad arguments.
    for (file, verb, args) in [
        (
            "nested_diff.json",
            "workflow_diff",
            &["n", "run_a.json", "run_b.json"][..],
        ),
        ("nested_catalog.json", "workflow_catalog", &["nested"][..]),
    ] {
        let steps = [step("inner", "dev_self_host", verb, args, &[], &[])];
        let base = manifest("nested", &steps);
        let sweep = format!(
            r#"{{"schema":"forge.workflow-schedule.v1","name":"nested","base":{base},"matrix":{{}},"max_parallel_per_wave":1,"artifact_policies":{{}}}}"#
        );
        fs::write(dir.path(file), base).unwrap();
        fs::write(dir.path(&format!("sweep_{file}")), sweep).unwrap();
    }
    let tampered = read_text(&dir.path("base.json")).replacen("\"base\"", "\"bass\"", 1);
    fs::write(dir.path("tampered.json"), tampered).unwrap();

    let diff_nested = "may not nest workflow_diff";
    let catalog_nested = "may not nest workflow_catalog";
    let cases = [
        (
            "workflow_run nests workflow_diff",
            "workflow_run nested_diff.json",
            diff_nested,
        ),
        (
            "workflow_run nests workflow_catalog",
            "workflow_run nested_catalog.json",
            catalog_nested,
        ),
        (
            "workflow_run_cached nests workflow_diff",
            "workflow_run_cached nested_diff.json nested.run.json",
            diff_nested,
        ),
        (
            "workflow_run_cached nests workflow_catalog",
            "workflow_run_cached nested_catalog.json nested.run.json",
            catalog_nested,
        ),
        (
            "workflow_schedule nests workflow_diff",
            "workflow_schedule sweep_nested_diff.json",
            diff_nested,
        ),
        (
            "workflow_schedule nests workflow_catalog",
            "workflow_schedule sweep_nested_catalog.json",
            catalog_nested,
        ),
        (
            "tampered snapshot",
            "workflow_diff bad base.json tampered.json",
            "run tampered.json",
        ),
        (
            "missing run",
            "workflow_diff bad base.json nope.json",
            "run nope.json",
        ),
        (
            "diff traversal name",
            "workflow_diff ../evil base.json short.json",
            "bad name",
        ),
        (
            "unknown recipe",
            "workflow_catalog bad no_such_recipe",
            "no_such_recipe",
        ),
        (
            "catalog traversal name",
            "workflow_catalog ../evil",
            "bad name",
        ),
        ("traversal name", "gis_cam_bridge ../evil", "bad name"),
        ("bad mode", "fluid_sim_bridge bad lava", "bad mode 'lava'"),
        ("bad laps", "crash_race_bridge bad -1", "bad laps '-1'"),
        (
            "out-of-range loudness",
            "daw_mixdown_bridge bad 3",
            "target_lufs",
        ),
        ("no angles", "sculpt_path_tracer_bridge bad 0", "turntable"),
        (
            "bad speed",
            "destruction_fracture_bridge bad NaN",
            "bad impactor_speed_mps",
        ),
        (
            "bad usage",
            "crash_io_bridge",
            "usage: crash_io_bridge <name> [steps]",
        ),
        (
            "bad catalog usage",
            "workflow_catalog",
            "usage: workflow_catalog",
        ),
        ("bad diff usage", "workflow_diff", "usage: workflow_diff"),
    ];
    // Each case has its own copy of the saved project, so cases can overlap.
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..REFUSAL_WORKERS {
            scope.spawn(|| {
                while let Some((i, (context, line, needle))) = {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    cases.get(i).map(|case| (i, *case))
                } {
                    let project = dir.path(&format!("case{i}.bssession"));
                    fs::write(&project, &saved).unwrap();
                    let script = format!("{line}\nset_audio_fx lowpass\nproject_save\n");
                    let script_name = format!("case{i}.bs");
                    fs::write(dir.path(&script_name), script).unwrap();
                    let session = project.to_str().expect("utf-8 temp path");
                    let out = run_studio(&dir, &["--session", session, "--script", &script_name]);
                    refused(&out, context, needle);
                    assert_eq!(
                        fs::read(&project).unwrap(),
                        saved,
                        "{context} changed the saved project"
                    );
                    let written = files_below(&dir.path(&format!("case{i}_artifacts")));
                    assert!(written.is_empty(), "{context} wrote {written:?}");
                }
            });
        }
    });
    assert!(!dir.path("nested.run.json").exists());
    assert!(!dir.path("evil.diff.json").exists());
    assert!(!dir.path("evil.catalog.json").exists());
}

/// An output folder replaced by a symlink is refused, and nothing is written
/// through it.
#[cfg(unix)]
#[test]
fn iw8_verbs_refuse_a_symlinked_output_folder() {
    let dir = Scratch::new("symlink");
    let project = dir.arg("iw8.bssession");
    fs::write(dir.path("init.bs"), format!("project_save_as {project}\n")).unwrap();
    ok(&run_studio(&dir, &["--script", "init.bs"]), "bootstrap");
    let outside = dir.path("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(dir.path("iw8_artifacts")).unwrap();
    for (area, line) in [
        ("catalog", "workflow_catalog studio"),
        ("gis_cam", "gis_cam_bridge relief"),
    ] {
        std::os::unix::fs::symlink(&outside, dir.path("iw8_artifacts").join(area)).unwrap();
        fs::write(dir.path("link.bs"), format!("{line}\n")).unwrap();
        let out = run_studio(&dir, &["--session", &project, "--script", "link.bs"]);
        refused(&out, line, "is not a real directory");
    }
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

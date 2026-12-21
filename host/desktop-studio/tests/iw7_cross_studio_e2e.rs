//! IW7-wire: cross-studio end-to-end run of the real `broadsword-studio` binary.
//!
//! 1. A bootstrap process creates an empty project in a fresh folder, beside
//!    one Rust source file for the diagnostics bridge, a
//!    `forge.workflow-schedule.v1` parameter matrix over two crash speeds and a
//!    `forge.workflow.v1` manifest that chains two IW7 bridges.
//! 2. Process 1 runs every IW7 bridge verb, the schedule (four planned steps
//!    in two waves, every artifact policy verified on disk), the manifest
//!    through `workflow_run_cached`, and `workflow_report` over the manifest
//!    and its journal, then saves the project. The test decodes the PNGs and
//!    parses the JSON, SARIF, CSV, WAV, EDL, Markdown and DOT files written.
//! 3. Nested `workflow_*` steps in a schedule, a manifest run by
//!    `workflow_run` or `workflow_run_cached`, a failed artifact policy,
//!    unsafe names and bad arguments exit non-zero and leave the saved
//!    project unchanged.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_api::workflow_runner::{StepStatus, WorkflowRunJournal};
use foundation::json::{JsonValue, parse_json};
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png_raw;

const STUDIO_BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");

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
            "forge-iw7-wire-{tag}-{}-{stamp}",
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
        r#"{{"schema":"forge.workflow.v1","name":"{name}","description":"IW7 cross-studio chain","steps":[{}]}}"#,
        steps.join(",")
    )
}

fn requirement(path: &str, min_bytes: u64) -> String {
    format!(r#"{{"path":"{path}","min_bytes":{min_bytes},"max_bytes":67108864,"sha256":null}}"#)
}

/// A schedule over `speeds`: a crash run per speed, then a color proof sheet
/// that depends on it, with artifact policies on both steps.
fn schedule(base_steps: &[String], speeds: &[&str], crash_policy: &[String]) -> String {
    format!(
        r#"{{"schema":"forge.workflow-schedule.v1","name":"iw7 crash sweep","base":{},"matrix":{{"speed":{}}},"max_parallel_per_wave":2,"artifact_policies":{{"crash":{{"artifacts":[{}]}},"sheet":{{"artifacts":[{}]}}}}}}"#,
        manifest("iw7 sweep base", base_steps),
        list(speeds),
        crash_policy.join(","),
        requirement("image/proof_${speed}/proof_sheet.png", 64)
    )
}

fn sweep_steps() -> Vec<String> {
    vec![
        step(
            "sheet",
            "image_texture",
            "image_color_sheet",
            &["proof_${speed}"],
            &["crash"],
            &[],
        ),
        step(
            "crash",
            "sim_analysis",
            "sim_crash_telemetry",
            &["crash_${speed}", "${speed}"],
            &[],
            &[],
        ),
    ]
}

fn crash_policy() -> Vec<String> {
    vec![
        requirement("crash/crash_${speed}/telemetry.csv", 1024),
        requirement("crash/crash_${speed}/pulse_plot.png", 64),
        requirement("crash/crash_${speed}/crash_report.json", 64),
    ]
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

/// Header line and data row count of a CSV file.
fn csv_rows(path: &Path) -> (String, usize) {
    let text = read_text(path);
    let mut lines = text.lines().filter(|l| !l.is_empty());
    let header = lines.next().expect("CSV header").to_owned();
    assert!(
        header.contains(','),
        "{}: header {header:?}",
        path.display()
    );
    (header, lines.count())
}

#[test]
fn iw7_bridges_schedule_and_report_run_through_the_real_binary() {
    let dir = Scratch::new("cross-studio");
    let project = dir.arg("iw7.bssession");
    let artifacts = dir.path("iw7_artifacts");

    // ---- Bootstrap: an empty project and the inputs beside it.
    fs::write(dir.path("init.bs"), format!("project_save_as {project}\n")).unwrap();
    ok(&run_studio(&dir, &["--script", "init.bs"]), "bootstrap");
    assert!(dir.path("iw7.bssession").is_file());
    fs::write(
        dir.path("kernel.rs"),
        "// TODO: tune the damper\nfn step(x: f64) -> f64 {\n    x * 0.5   \n}\n",
    )
    .unwrap();
    fs::write(
        dir.path("sweep.json"),
        schedule(&sweep_steps(), &["10", "14"], &crash_policy()),
    )
    .unwrap();
    fs::write(
        dir.path("chain.json"),
        manifest(
            "iw7 chain",
            &[
                step(
                    "proof",
                    "image_texture",
                    "image_color_sheet",
                    &["chain_sheet"],
                    &["fem"],
                    &[],
                ),
                step(
                    "fem",
                    "cad",
                    "cad_fem_study",
                    &["chain_beam", "250"],
                    &[],
                    &["cad://fem_bridge/chain_beam/chain_beam.cad_part.txt"],
                ),
            ],
        ),
    )
    .unwrap();

    // ---- Process 1: every bridge, the schedule, a cached run and its report.
    let script = "\
media_nle_delivery cut -20
cad_fem_study bracket 400
dcc_lod_chain rock 4
sim_matrix_sweep conv 5
sim_crash_telemetry frontal 12
image_color_sheet proof 0.5
audio_spectral master -3
dev_diagnostics audit
workflow_schedule sweep.json
workflow_run_cached chain.json run.json
workflow_report chain chain.json run.json
workflow_report plan chain.json
project_save
";
    fs::write(dir.path("author.bs"), script).unwrap();
    let out = ok(
        &run_studio(&dir, &["--session", &project, "--script", "author.bs"]),
        "process 1",
    );
    let saved = fs::read(dir.path("iw7.bssession")).unwrap();

    // NLE delivery: EDL, WAV mix, poster PNG and manifest JSON.
    let nle = query(&out, "media_nle_delivery");
    assert_eq!(field(nle, "edl"), "media/cut/cut.edl", "{nle}");
    let lufs: f64 = field(nle, "lufs").parse().unwrap();
    assert!((lufs + 20.0).abs() <= 0.1, "{nle}");
    let edl = read_text(&artifact(&artifacts, field(nle, "edl")));
    assert!(edl.contains("TITLE:"), "{edl}");
    assert!(field(nle, "events").parse::<usize>().unwrap() >= 3, "{nle}");
    assert_wav(&artifact(&artifacts, field(nle, "mix")));
    png_size(&artifact(&artifacts, field(nle, "poster")));
    let delivery = json(&artifact(&artifacts, field(nle, "manifest")));
    assert_eq!(
        delivery.get("schema").and_then(|v| v.as_str()),
        Some("forge.nle.delivery_manifest.v1")
    );

    // CAD -> FEM: nodal CSV, stress heatmap, structural report.
    let fem = queries(&out, "cad_fem_study")[0];
    assert_eq!(
        field(fem, "part"),
        "cad://fem_bridge/bracket/bracket.cad_part.txt"
    );
    assert!(field(fem, "tets").parse::<usize>().unwrap() > 0, "{fem}");
    let (header, rows) = csv_rows(&artifact(&artifacts, field(fem, "csv")));
    assert!(rows > 0, "{header}");
    png_size(&artifact(&artifacts, field(fem, "heatmap")));
    json(&artifact(&artifacts, field(fem, "report")));

    // DCC LOD chain: OBJ levels, metrics CSV, preview PNG, manifest JSON.
    let lod = query(&out, "dcc_lod_chain");
    let triangles: Vec<usize> = field(lod, "triangles")
        .split('|')
        .map(|t| t.parse().unwrap())
        .collect();
    assert_eq!(
        triangles.len(),
        field(lod, "lods").parse::<usize>().unwrap()
    );
    assert!(triangles.windows(2).all(|w| w[1] < w[0]), "{lod}");
    let obj = read_text(&artifact(&artifacts, field(lod, "lod0")));
    assert!(
        obj.lines().any(|l| l.starts_with("f ")),
        "lod0 has no faces"
    );
    let (_, metric_rows) = csv_rows(&artifact(&artifacts, field(lod, "metrics")));
    assert_eq!(metric_rows, triangles.len());
    png_size(&artifact(&artifacts, field(lod, "preview")));
    json(&artifact(&artifacts, field(lod, "manifest")));

    // Sim matrix sweep: CSV per step, SVG and PNG plots, JSON report.
    let sweep = query(&out, "sim_matrix_sweep");
    assert_eq!(field(sweep, "steps"), "5", "{sweep}");
    assert_eq!(field(sweep, "converged"), "true", "{sweep}");
    assert_eq!(csv_rows(&artifact(&artifacts, field(sweep, "csv"))).1, 5);
    assert!(read_text(&artifact(&artifacts, field(sweep, "plot_svg"))).contains("<svg"));
    png_size(&artifact(&artifacts, field(sweep, "plot_png")));
    json(&artifact(&artifacts, field(sweep, "report")));

    // Crash telemetry: CSV, pulse plot, report with bit-exact replay.
    let crash = queries(&out, "sim_crash_telemetry")[0];
    assert_eq!(field(crash, "bit_exact"), "true", "{crash}");
    let samples: usize = field(crash, "samples").parse().unwrap();
    assert_eq!(
        csv_rows(&artifact(&artifacts, field(crash, "telemetry"))).1,
        samples
    );
    png_size(&artifact(&artifacts, field(crash, "plot")));
    json(&artifact(&artifacts, field(crash, "report")));

    // Color proof sheet: PNG, SVG overlay, audit CSV, compliance JSON.
    let sheet = queries(&out, "image_color_sheet")[0];
    let swatches: usize = field(sheet, "swatches").parse().unwrap();
    assert_eq!(
        png_size(&artifact(&artifacts, field(sheet, "png"))),
        (320, 224)
    );
    assert!(read_text(&artifact(&artifacts, field(sheet, "svg"))).contains("<svg"));
    assert_eq!(
        csv_rows(&artifact(&artifacts, field(sheet, "csv"))).1,
        swatches
    );
    json(&artifact(&artifacts, field(sheet, "report")));

    // Audio spectral master: WAV, band CSV, spectrogram PNG, diagnostics JSON.
    let audio = query(&out, "audio_spectral");
    assert_wav(&artifact(&artifacts, field(audio, "wav")));
    assert!(csv_rows(&artifact(&artifacts, field(audio, "bands"))).1 > 0);
    png_size(&artifact(&artifacts, field(audio, "spectrogram")));
    let diag = json(&artifact(&artifacts, field(audio, "report")));
    assert_eq!(
        diag.get("schema").and_then(|v| v.as_str()),
        Some("forge.audio.spectral_diagnostics.v1")
    );

    // Dev diagnostics over the project folder's sources (kernel.rs, chain.json
    // and sweep.json; `.bs` scripts are not indexed): SARIF, hotspots, summary.
    let dev = query(&out, "dev_diagnostics");
    assert_eq!(field(dev, "files"), "3", "{dev}");
    let sarif = json(&artifact(&artifacts, field(dev, "sarif")));
    assert_eq!(sarif.get("version").and_then(|v| v.as_str()), Some("2.1.0"));
    let findings = field(dev, "warnings").parse::<usize>().unwrap()
        + field(dev, "notes").parse::<usize>().unwrap();
    assert!(findings > 0, "trailing space and TODO not reported: {dev}");
    assert!(csv_rows(&artifact(&artifacts, field(dev, "hotspots"))).1 > 0);
    json(&artifact(&artifacts, field(dev, "summary")));

    // Schedule: 2 speeds x 2 steps in 2 waves; 2 x 4 artifacts verified.
    let sched = query(&out, "workflow_schedule");
    assert_eq!(field(sched, "name"), "iw7 crash sweep", "{sched}");
    assert_eq!(field(sched, "cases"), "2", "{sched}");
    assert_eq!(field(sched, "waves"), "2", "{sched}");
    assert_eq!(field(sched, "steps"), "4", "{sched}");
    assert_eq!(field(sched, "ran"), "4", "{sched}");
    assert_eq!(field(sched, "verified"), "8", "{sched}");
    assert!(field(sched, "artifact_bytes").parse::<u64>().unwrap() > 4096);
    assert_eq!(field(sched, "schedule_sha256").len(), 64);
    let plan = json(&artifact(&artifacts, field(sched, "plan")));
    assert_eq!(
        plan.get("schema").and_then(|v| v.as_str()),
        Some("forge.workflow-schedule-plan.v1")
    );
    for speed in ["10", "14"] {
        let crash_dir = artifact(&artifacts, &format!("crash/crash_{speed}"));
        assert!(crash_dir.join("telemetry.csv").is_file(), "{speed}");
        png_size(&artifact(
            &artifacts,
            &format!("image/proof_{speed}/proof_sheet.png"),
        ));
    }
    // The two speeds produce different telemetry.
    assert_ne!(
        fs::read(artifact(&artifacts, "crash/crash_10/telemetry.csv")).unwrap(),
        fs::read(artifact(&artifacts, "crash/crash_14/telemetry.csv")).unwrap()
    );
    let crash_replies = queries(&out, "sim_crash_telemetry");
    assert_eq!(crash_replies.len(), 3, "one direct run and two scheduled");

    // Cached workflow over IW7 verbs, then its execution report.
    let run = query(&out, "workflow_run_cached");
    assert_eq!(field(run, "ran"), "2", "{run}");
    let journal =
        WorkflowRunJournal::from_json_str(&read_text(&dir.path("run.json"))).expect("journal");
    for id in ["fem", "proof"] {
        assert_eq!(
            journal.step(id).unwrap().status,
            StepStatus::Succeeded,
            "{id}"
        );
    }
    let report = query(&out, "workflow_report");
    let first_report = queries(&out, "workflow_report")[0];
    assert_eq!(field(first_report, "json"), "reports/chain.report.json");
    assert_eq!(
        field(first_report, "outcome"),
        "succeeded",
        "{first_report}"
    );
    assert_eq!(field(first_report, "journal"), "true");
    assert_eq!(field(first_report, "steps"), "2");
    assert_eq!(field(first_report, "critical_path"), "fem|proof");
    assert_eq!(field(first_report, "studios"), "cad:1|image_texture:1");
    assert_eq!(field(report, "outcome"), "planned", "{report}");
    assert_eq!(field(report, "journal"), "false");

    let report_json = json(&artifact(&artifacts, "reports/chain.report.json"));
    assert_eq!(
        report_json.get("schema").and_then(|v| v.as_str()),
        Some("forge.workflow-report.v1")
    );
    assert_eq!(
        report_json.get("workflow_name").and_then(|v| v.as_str()),
        Some("iw7 chain")
    );
    let md = read_text(&artifact(&artifacts, field(first_report, "md")));
    assert!(md.starts_with('#'), "{md}");
    assert!(md.contains("fem") && md.contains("proof"), "{md}");
    let dot = read_text(&artifact(&artifacts, field(first_report, "dot")));
    assert!(dot.starts_with("digraph"), "{dot}");
    assert!(
        dot.contains("\"fem\"") && dot.contains("\"proof\""),
        "{dot}"
    );
    assert!(artifact(&artifacts, "reports/plan.report.dot").is_file());

    // ---- Refusals: nested workflows, failed policies, unsafe input.
    let mut nested = sweep_steps();
    nested.push(step(
        "report",
        "dev_self_host",
        "workflow_report",
        &["x", "chain.json"],
        &["sheet"],
        &[],
    ));
    fs::write(
        dir.path("nested_sweep.json"),
        schedule(&nested, &["10"], &crash_policy()),
    )
    .unwrap();
    fs::write(
        dir.path("nested_chain.json"),
        manifest(
            "nested",
            &[step(
                "inner",
                "dev_self_host",
                "workflow_schedule",
                &["sweep.json"],
                &[],
                &[],
            )],
        ),
    )
    .unwrap();
    let mut missing = crash_policy();
    missing.push(requirement("crash/crash_${speed}/missing.bin", 1));
    fs::write(
        dir.path("missing_sweep.json"),
        schedule(&sweep_steps(), &["11"], &missing),
    )
    .unwrap();
    let mut escape = crash_policy();
    escape.push(requirement("../iw7.bssession", 1));
    fs::write(
        dir.path("escape_sweep.json"),
        schedule(&sweep_steps(), &["12"], &escape),
    )
    .unwrap();

    for (context, line, needle) in [
        (
            "schedule nests workflow_report",
            "workflow_schedule nested_sweep.json",
            "may not nest workflow_report",
        ),
        (
            "workflow_run nests workflow_schedule",
            "workflow_run nested_chain.json",
            "may not nest workflow_schedule",
        ),
        (
            "workflow_run_cached nests workflow_schedule",
            "workflow_run_cached nested_chain.json nested.run.json",
            "may not nest workflow_schedule",
        ),
        (
            "missing scheduled artifact",
            "workflow_schedule missing_sweep.json",
            "missing.bin",
        ),
        (
            "policy escapes the artifact root",
            "workflow_schedule escape_sweep.json",
            "path must not contain '.' or '..' components",
        ),
        (
            "missing schedule",
            "workflow_schedule nope.json",
            "schedule nope.json",
        ),
        (
            "report traversal name",
            "workflow_report ../evil chain.json",
            "bad name",
        ),
        (
            "report bad journal",
            "workflow_report chain chain.json sweep.json",
            "journal",
        ),
        ("traversal name", "dcc_lod_chain ../evil", "bad name"),
        (
            "bad speed",
            "sim_crash_telemetry crash fast",
            "bad speed_mps",
        ),
        (
            "out-of-range speed",
            "sim_crash_telemetry crash 99",
            "initial_speed_mps 99 out of range",
        ),
        ("bad usage", "audio_spectral", "usage: audio_spectral"),
        (
            "bad report usage",
            "workflow_report",
            "usage: workflow_report",
        ),
    ] {
        let script = format!("{line}\nset_audio_fx lowpass\nproject_save\n");
        fs::write(dir.path("bad.bs"), script).unwrap();
        let out = run_studio(&dir, &["--session", &project, "--script", "bad.bs"]);
        refused(&out, context, needle);
        assert_eq!(
            fs::read(dir.path("iw7.bssession")).unwrap(),
            saved,
            "{context} changed the saved project"
        );
    }
    assert!(!dir.path("nested.run.json").exists());
    // The failed policy stopped the schedule after its first wave; the
    // unsafe policy was refused before any step ran.
    assert!(artifact(&artifacts, "crash/crash_11/telemetry.csv").is_file());
    assert!(!artifact(&artifacts, "image/proof_11").exists());
    assert!(!artifact(&artifacts, "crash/crash_12").exists());
    assert!(!dir.path("evil.report.json").exists());
}

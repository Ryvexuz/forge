//! IW5-wire: cross-studio end-to-end run of the real `broadsword-studio` binary.
//!
//! 1. A bootstrap process creates an empty project in a fresh folder, beside a
//!    `forge.workflow.v1` manifest chaining seven IW5 bridge verbs across CAD,
//!    Sim, DCC, Physics, Lookdev, Dev and Media (listed out of order; the DAG
//!    decides the order).
//! 2. Process 1 opens the project with `--session`, runs `workflow_run`, opens
//!    a DAW v2 workspace with a MIDI clip, changes the master FX, runs the Geo
//!    preset and saves the project.
//! 3. The saved file holds valid `audio_daw` and `geo_scene` documents and
//!    every managed document in it passes `prepare_all`.
//! 4. Process 2 reopens the project with `--session`: the Audio and Geo
//!    document digests match process 1 and nothing is unsaved.
//! 5. Cyclic, malformed, nesting and non-producing manifests exit non-zero
//!    and leave the saved project unchanged.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use desktop_studio::StudioSessionData;
use desktop_studio::project_docs::{self, audio_daw, geo_scene};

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
            "forge-iw5-wire-{tag}-{}-{stamp}",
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
        r#"{{"schema":"forge.workflow.v1","name":"{name}","description":"IW5 cross-studio chain","steps":[{}]}}"#,
        steps.join(",")
    )
}

/// The seven IW5 verbs, listed out of dependency order.
fn cross_studio_steps() -> Vec<String> {
    vec![
        step(
            "promo",
            "media",
            "media_mograph",
            &["bracket_promo", "FORGE"],
            &["intel"],
            &["media://mograph/bracket_promo/manifest.json"],
        ),
        step(
            "intel",
            "dev_self_host",
            "dev_intel_snapshot",
            &["bracket_intel"],
            &["lookdev"],
            &[
                "dev://intel/bracket_intel/snapshot.json",
                "dev://intel/bracket_intel/summary.txt",
            ],
        ),
        step(
            "plate",
            "cad",
            "cad_sketch_cam",
            &["bracket", "80", "50", "6"],
            &[],
            &[
                "cad://sketch_cam/bracket/step",
                "cad://sketch_cam/bracket/gcode",
                "cad://sketch_cam/bracket/manifest.json",
            ],
        ),
        step(
            "flow",
            "sim_analysis",
            "sim_field_study",
            &["bracket_flow", "cfd"],
            &["plate"],
            &[
                "sim://field_study/bracket_flow/heatmap.png",
                "sim://field_study/bracket_flow/report.json",
            ],
        ),
        step(
            "rig",
            "dcc",
            "dcc_character_bundle",
            &["operator", "16"],
            &["flow"],
            &[
                "dcc://character/operator/rig.json",
                "dcc://character/operator/clip.json",
            ],
        ),
        step(
            "drop",
            "dcc",
            "physics_sandbox",
            &["bracket_drop", "20"],
            &["rig"],
            &["physics://sandbox/bracket_drop/report.json"],
        ),
        step(
            "lookdev",
            "image_texture",
            "lookdev_turntable",
            &["bracket_look", "4"],
            &["drop"],
            &[
                "render://lookdev/bracket_look/contact_sheet.png",
                "render://lookdev/bracket_look/manifest.json",
            ],
        ),
    ]
}

#[test]
fn workflow_drives_seven_studios_and_audio_geo_docs_reopen_in_a_second_process() {
    let dir = Scratch::new("cross-studio");
    let project = dir.arg("iw5.bssession");

    // ---- Bootstrap: an empty project on disk for `--session` to open.
    fs::write(dir.path("init.bs"), format!("project_save_as {project}\n")).unwrap();
    ok(&run_studio(&dir, &["--script", "init.bs"]), "bootstrap");
    assert!(dir.path("iw5.bssession").is_file());

    fs::write(
        dir.path("chain.workflow.json"),
        manifest("iw5 cross studio", &cross_studio_steps()),
    )
    .unwrap();

    // ---- Process 1: run the workflow, edit Audio and Geo, save.
    let script1 = "\
query project_docs
workflow_run chain.workflow.json
daw_open
daw_add_midi
set_audio_fx warm
run_studio geo
query project_docs
project_save
query project
";
    fs::write(dir.path("author.bs"), script1).unwrap();
    let out1 = ok(
        &run_studio(&dir, &["--session", &project, "--script", "author.bs"]),
        "process 1 author",
    );

    let run = query(&out1, "workflow_run");
    assert_eq!(field(run, "steps"), "7", "{out1}");
    assert_eq!(field(run, "produced"), "13", "{out1}");

    // Each bridge ran once, in DAG order.
    let order = [
        "cad_sketch_cam",
        "sim_field_study",
        "dcc_character_bundle",
        "physics_sandbox",
        "lookdev_turntable",
        "dev_intel_snapshot",
        "media_mograph",
    ];
    for verb in order {
        assert_eq!(queries(&out1, verb).len(), 1, "{verb}: {out1}");
    }
    let positions: Vec<usize> = order
        .iter()
        .map(|verb| out1.find(&format!("{verb}=")).unwrap())
        .collect();
    assert!(positions.windows(2).all(|w| w[0] < w[1]), "{out1}");

    assert_eq!(field(query(&out1, "cad_sketch_cam"), "dof"), "0");
    assert_eq!(field(query(&out1, "sim_field_study"), "kind"), "cfd_cavity");
    assert_eq!(field(query(&out1, "dcc_character_bundle"), "frames"), "16");
    assert_eq!(field(query(&out1, "physics_sandbox"), "steps"), "20");
    let look = query(&out1, "lookdev_turntable");
    assert_eq!(field(look, "angles"), "4");
    assert_eq!(field(look, "distinct"), "true");
    // The snapshot indexes the manifest JSON in the project folder and
    // profiles the five bridge runs before it.
    let intel = query(&out1, "dev_intel_snapshot");
    assert_eq!(field(intel, "files"), "1", "{intel}");
    assert_eq!(field(intel, "frames"), "5", "{intel}");
    assert_eq!(field(query(&out1, "media_mograph"), "frames"), "8");

    let docs = queries(&out1, "project_docs");
    assert_eq!(docs.len(), 2, "{out1}");
    assert_eq!(field(docs[0], "managed"), "9");
    assert_eq!(field(docs[0], "audio_daw"), "none");
    assert_eq!(field(docs[0], "geo_scene"), "none");
    let audio_digest = field(docs[1], "audio_daw");
    let geo_digest = field(docs[1], "geo_scene");
    assert_eq!(audio_digest.len(), 64, "{out1}");
    assert_eq!(geo_digest.len(), 64, "{out1}");
    assert_eq!(field(query(&out1, "project"), "unsaved"), "", "{out1}");

    // ---- The saved project holds valid Audio and Geo documents.
    let saved = StudioSessionData::load_from_path(&dir.path("iw5.bssession")).unwrap();
    let audio_text = saved
        .studio_doc(audio_daw::DOC_KEY)
        .expect("audio_daw saved");
    let audio = audio_daw::prepare(audio_text).expect("audio_daw valid");
    let daw = audio.daw_v2().expect("DAW v2 workspace saved");
    assert!(!daw.tracks().is_empty());
    assert_eq!(
        foundation::sha256::sha256_hex(audio_text.as_bytes()),
        audio_digest
    );
    let geo_text = saved
        .studio_doc(geo_scene::DOC_KEY)
        .expect("geo_scene saved");
    let geo = geo_scene::prepare(geo_text).expect("geo_scene valid");
    assert_ne!(geo.geo_state().last_dem_dims, (0, 0));
    let prepared = project_docs::prepare_all(&saved).expect("all managed docs valid");
    assert!(prepared.audio_daw.is_some() && prepared.geo_scene.is_some());
    assert_eq!(project_docs::MANAGED_DOC_KEYS.len(), 9);
    let saved_bytes = fs::read(dir.path("iw5.bssession")).unwrap();

    // ---- Process 2: reopen and confirm both documents round-trip.
    let script2 = "\
query project_docs
query daw
query audio_fx
query project
";
    fs::write(dir.path("reopen.bs"), script2).unwrap();
    let out2 = ok(
        &run_studio(&dir, &["--session", &project, "--script", "reopen.bs"]),
        "process 2 reopen",
    );
    let reopened = query(&out2, "project_docs");
    assert_eq!(field(reopened, "managed"), "9");
    assert_eq!(field(reopened, "audio_daw"), audio_digest, "{out2}");
    assert_eq!(field(reopened, "geo_scene"), geo_digest, "{out2}");
    assert!(query(&out2, "daw").starts_with("active=true"), "{out2}");
    assert_eq!(query(&out2, "audio_fx"), "warm", "{out2}");
    assert_eq!(field(query(&out2, "project"), "unsaved"), "", "{out2}");

    // ---- Bad manifests fail closed before the save line runs.
    let cyclic = manifest(
        "cyclic",
        &[
            step(
                "a",
                "cad",
                "cad_sketch_cam",
                &["loop_a", "80", "50", "6"],
                &["b"],
                &[],
            ),
            step(
                "b",
                "media",
                "media_mograph",
                &["loop_b", "LOOP"],
                &["a"],
                &[],
            ),
        ],
    );
    let nested = manifest(
        "nested",
        &[step(
            "again",
            "dev_self_host",
            "workflow_run",
            &["chain.workflow.json"],
            &[],
            &[],
        )],
    );
    let missing_output = manifest(
        "missing output",
        &[step(
            "plate",
            "cad",
            "cad_sketch_cam",
            &["lonely", "80", "50", "6"],
            &[],
            &["cad://sketch_cam/someone_else/step"],
        )],
    );
    let truncated = manifest("truncated", &cross_studio_steps());
    let truncated = &truncated[..truncated.len() / 2];
    for (name, text, needle) in [
        ("cyclic.json", cyclic.as_str(), "cycle"),
        ("nested.json", nested.as_str(), "may not nest workflow_run"),
        ("missing.json", missing_output.as_str(), "did not produce"),
        ("truncated.json", truncated, "JSON"),
    ] {
        fs::write(dir.path(name), text).unwrap();
        let script = format!("workflow_run {name}\nset_audio_fx lowpass\nproject_save\n");
        fs::write(dir.path("bad.bs"), script).unwrap();
        let out = run_studio(&dir, &["--session", &project, "--script", "bad.bs"]);
        refused(&out, name, needle);
        assert_eq!(
            fs::read(dir.path("iw5.bssession")).unwrap(),
            saved_bytes,
            "{name} changed the saved project"
        );
    }
}

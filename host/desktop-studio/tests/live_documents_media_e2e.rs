//! W10-wire2: the live-document verbs `daw_live_mixdown`, `image_live_pbr`,
//! `media_live_delivery`, `dcc_live_lod` and `cad_live_fem`, run through the
//! real `broadsword-studio` binary and through `run_script_text`.
//!
//! A live CAD solid needs the native OCCT library. Without it the CAD verb must
//! refuse the part, and that refusal is what these tests then check.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use compositor::ColorWheelsGrade;
use desktop_studio::DesktopStudioApp;
use desktop_studio::cad_workspace::{
    ActiveCadPart, CadWorkspace, DeferredCadPart, is_occt_available,
};
use desktop_studio::media_workspace::MediaWorkspaceConfig;
use desktop_studio::project_docs::artifact_index::ArtifactIndex;
use desktop_studio::studio_shell::{ImageDocument, StudioId};
use foundation::json::{JsonValue, parse_json};
use parametric_cad::history::Command as CadCommand;
use parametric_cad::model::{
    ExtrudeSpec, FeatureId, FeatureKind, FeatureNode, SketchConstraint, SketchPlane, SketchPoint,
    SketchSegment, SketchSpec,
};
use parametric_cad::occt::FlangedBracketParams;
use parametric_cad::settings::ParametricConfig;
use parametric_cad::transaction::PartSession;
use raster::layer::BlendMode;
use texture_author::decode_rgba8_png;

const STUDIO_BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");

const MIXDOWN: &str = "daw_live_mixdown song -18";
const PBR: &str = "image_live_pbr paint 0=albedo";
const DELIVERY: &str = "media_live_delivery reel";
const LOD: &str = "dcc_live_lod house 0.6 0.3";
const FEM: &str = "cad_live_fem bracket steel fix=z_min z_max=0:0:-200 cells=10";

/// The files each verb leaves, relative to `demo_artifacts/live`.
const MIXDOWN_FILES: &[&str] = &[
    "daw/song/song_delivery_report.json",
    "daw/song/song_manifest.json",
    "daw/song/song_master.wav",
    "daw/song/stem_Keys_1.wav",
    "daw/song/stem_Take_1.wav",
];
const PBR_FILES: &[&str] = &[
    "image/paint/albedo.png",
    "image/paint/material_set.json",
    "image/paint/normal.png",
    "image/paint/orm.png",
];
const DELIVERY_FILES: &[&str] = &[
    "media/reel/reel.edl",
    "media/reel/reel_delivery.json",
    "media/reel/reel_mix.wav",
    "media/reel/reel_poster.png",
];
const LOD_FILES: &[&str] = &[
    "dcc/house/base.obj",
    "dcc/house/lod0.obj",
    "dcc/house/lod1.obj",
    "dcc/house/lod2.obj",
    "dcc/house/lod_manifest.json",
    "dcc/house/lod_metrics.csv",
    "dcc/house/lod_preview.png",
];
const FEM_FILES: &[&str] = &[
    "cad/bracket/bracket.cad_solid_fem.json",
    "cad/bracket/bracket.cad_solid_fem.vtk",
];

/// Temporary folder, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forge_w10_wire2_{label}_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    /// The project's folder, kept apart from scripts.
    fn project(&self) -> PathBuf {
        let folder = self.0.join("project");
        fs::create_dir_all(&folder).expect("create project dir");
        folder.join("demo.bssession")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs `script` on the saved project in the real binary.
fn studio(dir: &Scratch, project: &Path, script: &str) -> Output {
    let path = dir.0.join("run.bs");
    fs::write(&path, script).expect("write script");
    Command::new(STUDIO_BIN)
        .current_dir(&dir.0)
        .arg("--session")
        .arg(project)
        .arg("--script")
        .arg(&path)
        .output()
        .expect("start broadsword-studio")
}

fn studio_ok(dir: &Scratch, project: &Path, script: &str) -> String {
    let out = studio(dir, project, script);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{script}\nstdout={stdout}\nstderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

fn studio_err(dir: &Scratch, project: &Path, script: &str) -> String {
    let out = studio(dir, project, script);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success(), "{script} succeeded");
    assert!(!stderr.contains("panicked"), "{script}: {stderr}");
    stderr
}

/// Every file and folder below `root`, with file contents.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).expect("read folder") {
            let path = entry.expect("entry").path();
            let content = if path.is_dir() {
                folders.push(path.clone());
                None
            } else {
                Some(fs::read(&path).expect("read file"))
            };
            found.insert(path, content);
        }
    }
    found
}

/// A 32x16 image with a red base and a roughness layer.
fn painted_image() -> ImageDocument {
    let mut image = ImageDocument::with_background_srgb(32, 16, [200, 40, 30, 255]).expect("image");
    let rough = image
        .add_solid_layer_srgb(
            "Roughness",
            BlendMode::Normal,
            1.0,
            [64, 64, 64, 255],
            0.5,
            0.0,
        )
        .expect("roughness layer");
    assert_eq!(rough, 1);
    image
}

/// A CAD part without a live solid, as a project opened without OCCT has.
fn deferred_part() -> ActiveCadPart {
    let corners = [(0.0, 0.0), (60.0, 0.0), (60.0, 20.0), (0.0, 20.0)];
    let sketch = SketchSpec {
        plane: SketchPlane::XY,
        points: (0..)
            .zip(corners)
            .map(|(id, (x, y))| SketchPoint { id, x, y })
            .collect(),
        segments: (0..4)
            .map(|id| SketchSegment {
                id,
                start: id,
                end: (id + 1) % 4,
            })
            .collect(),
        constraints: (0..)
            .zip(corners)
            .map(|(point, (x, y))| SketchConstraint::FixedPoint { point, x, y })
            .collect(),
    };
    let extrude = ExtrudeSpec {
        sketch: FeatureId(1),
        base_solid: None,
        attach_face: None,
        height_mm: 10.0,
        height_dim_name: Some("height".to_owned()),
        direction_sign: 1,
    };
    let mut session =
        PartSession::new(ParametricConfig::default_config().expect("config")).expect("session");
    for (id, kind) in [
        (FeatureId(1), FeatureKind::Sketch(sketch)),
        (FeatureId(2), FeatureKind::Extrude(extrude)),
    ] {
        session
            .apply_command(CadCommand::AddFeature(FeatureNode { id, kind }))
            .expect("add feature");
    }
    let pcad = session.save_to_string().expect("serialize part");
    ActiveCadPart::deferred(
        DeferredCadPart::from_pcad_str("bar", None, &pcad, 0.1, 0.3).expect("deferred part"),
    )
}

/// An app with a document open in each of the five studios, saved to `project`.
fn app_with_documents(project: &Path) -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.image_doc = Some(painted_image());
    app.set_active_cad_part(Some(if is_occt_available() {
        ActiveCadPart::live(
            CadWorkspace::flanged_bracket("bracket", FlangedBracketParams::default())
                .expect("live bracket"),
        )
    } else {
        deferred_part()
    }));

    app.select_studio(StudioId::Media);
    app.open_media_workspace_with(MediaWorkspaceConfig {
        width: 128,
        height: 72,
        fps: 24,
        sample_rate: 48_000,
        cache_bytes: 4 << 20,
    })
    .expect("open media workspace");
    app.run_script_text("daw_open\ndaw_add_take\ndaw_add_midi")
        .expect("author song");
    app.select_studio(StudioId::Dcc);
    app.run_script_text("model_new").expect("author model");
    app.save_project_as(project).expect("save project");
    app
}

fn live_paths(groups: &[&[&str]]) -> Vec<String> {
    let mut paths: Vec<_> = groups
        .iter()
        .flat_map(|files| files.iter())
        .map(|file| format!("demo_artifacts/live/{file}"))
        .collect();
    paths.sort();
    paths
}

fn indexed_paths(index: &ArtifactIndex) -> Vec<String> {
    let mut paths: Vec<_> = index.records().map(|r| r.path().to_owned()).collect();
    paths.sort();
    paths
}

#[test]
fn binary_runs_all_five_verbs_saves_and_reopens() {
    let dir = Scratch::new("flow");
    let project = dir.project();
    let folder = project.parent().expect("project folder");
    drop(app_with_documents(&project));
    let authored = snapshot(folder);
    assert_eq!(authored.len(), 1, "only the project file");

    let mut lines = vec![MIXDOWN, PBR, DELIVERY, LOD];
    let mut groups = vec![MIXDOWN_FILES, PBR_FILES, DELIVERY_FILES, LOD_FILES];
    let mut replies = vec![
        "manifest=audio://daw_mixdown/song/song_manifest.json",
        "stems=2;",
        "files=5;dir=demo_artifacts/live/daw/song",
        "size=32x16;layers=2;maps=3",
        "files=4;dir=demo_artifacts/live/image/paint",
        // The default clip list: two shots and two sounds over 14 s at 24 fps.
        "events=4;frames=336;lufs=-23.",
        "files=4;dir=demo_artifacts/live/media/reel",
        "lods=3;triangles=",
        "files=7;dir=demo_artifacts/live/dcc/house",
    ];
    if is_occt_available() {
        lines.push(FEM);
        groups.push(FEM_FILES);
        replies.push("report=cad://solid_fem/bracket/bracket.cad_solid_fem.json");
        replies.push("files=2;dir=demo_artifacts/live/cad/bracket");
    } else {
        let error = studio_err(&dir, &project, FEM);
        assert!(error.contains("has no live OCCT solid"), "{error}");
        assert_eq!(snapshot(folder), authored);
    }
    let expected = live_paths(&groups);
    let health = format!("artifacts=records={0};intact={0};bad=0", expected.len());
    let verbs = lines.join("\n");

    let stdout = studio_ok(
        &dir,
        &project,
        &format!("{verbs}\nquery artifacts\nproject_save\n"),
    );
    for reply in replies.into_iter().chain([health.as_str()]) {
        assert!(stdout.contains(reply), "missing {reply:?} in {stdout}");
    }
    let saved = snapshot(folder);
    let files: Vec<String> = saved
        .iter()
        .filter(|(_, content)| content.is_some())
        .map(|(path, _)| {
            let relative = path.strip_prefix(folder).expect("inside the project");
            relative.to_string_lossy().replace('\\', "/")
        })
        .filter(|path| path != "demo.bssession")
        .collect();
    assert_eq!(files.len(), expected.len());
    assert!(
        expected.iter().all(|path| files.contains(path)),
        "{files:?}"
    );

    // A second process sees the same records and changes nothing.
    let reopened = studio_ok(&dir, &project, "query artifacts\n");
    assert!(reopened.contains(&health), "{reopened}");
    assert_eq!(snapshot(folder), saved);

    let mut app = DesktopStudioApp::new_cpu_preview();
    let report = app.open_project_checked(&project).expect("reopen");
    assert!(report.is_clean(), "{report}");
    let index = app.artifact_index().expect("index");
    assert_eq!(indexed_paths(&index), expected);
    drop(app);

    // The reopened documents are live: the same verbs write the same bytes.
    let rerun = studio_ok(&dir, &project, &format!("{verbs}\nquery artifacts\n"));
    assert!(rerun.contains(&health), "{rerun}");
    assert_eq!(snapshot(folder), saved);
}

#[test]
fn bad_input_fails_closed_and_leaves_no_files() {
    let dir = Scratch::new("bad");
    let project = dir.project();
    let folder = project.parent().expect("project folder");
    drop(app_with_documents(&project));
    let before = snapshot(folder);
    assert_eq!(before.len(), 1, "only the project file");

    let long = "n".repeat(49);
    let mut cases = vec![
        ("daw_live_mixdown".to_owned(), "usage: "),
        ("daw_live_mixdown song -18 -20".to_owned(), "usage: "),
        ("daw_live_mixdown ../song".to_owned(), "bad name"),
        (format!("daw_live_mixdown {long}"), "1..=48 bytes"),
        ("daw_live_mixdown song loud".to_owned(), "bad target_lufs"),
        (
            "daw_live_mixdown song 3".to_owned(),
            "target_lufs 3 outside",
        ),
        ("image_live_pbr".to_owned(), "usage: "),
        ("image_live_pbr nul".to_owned(), "bad name"),
        (
            "image_live_pbr paint 0=glow".to_owned(),
            "bad layer channel '0=glow'",
        ),
        (
            "image_live_pbr paint top=albedo".to_owned(),
            "bad layer channel",
        ),
        (
            "image_live_pbr paint 0=albedo 0=height".to_owned(),
            "layer 0 is given twice",
        ),
        (
            "image_live_pbr paint 7=albedo".to_owned(),
            "references layer index 7",
        ),
        ("media_live_delivery".to_owned(), "usage: "),
        ("media_live_delivery a/b".to_owned(), "bad name"),
        (format!("media_live_delivery {long}"), "1..=48"),
        ("media_live_delivery reel NaN".to_owned(), "bad target_lufs"),
        // The bridge checks the range, so this one fails in the background job.
        (
            "media_live_delivery reel -5".to_owned(),
            "bridge execution failed: ",
        ),
        ("dcc_live_lod".to_owned(), "usage: "),
        ("dcc_live_lod con".to_owned(), "bad name"),
        ("dcc_live_lod house half".to_owned(), "bad ratio 'half'"),
        (
            "dcc_live_lod house 0.3 0.6".to_owned(),
            "strictly below the previous ratio",
        ),
        ("dcc_live_lod house 1.5".to_owned(), "outside (0, 1)"),
        ("cad_live_fem bracket steel".to_owned(), "usage: "),
        ("cad_live_fem ../b steel fix=z_min".to_owned(), "bad name"),
        (
            "cad_live_fem bracket cheese fix=z_min".to_owned(),
            "bad material 'cheese'",
        ),
        (
            "cad_live_fem bracket steel z_min".to_owned(),
            "bad argument 'z_min'",
        ),
        (
            "cad_live_fem bracket steel fix=top".to_owned(),
            "bad side 'top'",
        ),
        (
            "cad_live_fem bracket steel fix=z_min z_max=0:1".to_owned(),
            "bad force '0:1'",
        ),
        (
            "cad_live_fem bracket steel fix=z_min z_max=0:0:0".to_owned(),
            "non-zero force",
        ),
        (
            "cad_live_fem bracket steel fix=z_min".to_owned(),
            "at least one load",
        ),
        (
            "cad_live_fem bracket steel z_max=0:0:-1".to_owned(),
            "at least one support",
        ),
        (
            "cad_live_fem bracket steel fix=z_min fix=z_min z_max=0:0:-1".to_owned(),
            "duplicate name `fix_z_min`",
        ),
        (
            "cad_live_fem bracket steel fix=z_min z_max=0:0:-1 cells=8 cells=9".to_owned(),
            "'cells' is given twice",
        ),
    ];
    if is_occt_available() {
        // Only the solver sees that the load is on the held side.
        cases.push((
            "cad_live_fem bracket steel fix=z_min z_min=0:0:-1 cells=8".to_owned(),
            "bridge execution failed: ",
        ));
    } else {
        cases.push((FEM.to_owned(), "has no live OCCT solid"));
    }
    for (script, expected) in cases {
        let error = studio_err(&dir, &project, &script);
        assert!(error.contains("script line 1: "), "{script}: {error}");
        assert!(error.contains(expected), "{script}: {error}");
        assert_eq!(snapshot(folder), before, "{script}");
    }
}

#[test]
fn unusable_documents_fail_closed() {
    let dir = Scratch::new("documents");
    let project = dir.project();
    let folder = project.parent().expect("project folder");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.save_project_as(&project).expect("save project");
    let files = snapshot(folder);
    let assets = app.workspace.context.doc.db.asset_count();
    let index = app.artifact_index().expect("index");
    let refused = |app: &mut DesktopStudioApp, line: &str, expected: &str| {
        let error = app.run_script_text(line).expect_err(line);
        assert!(error.contains(expected), "{line}: {error}");
        assert_eq!(app.workspace.context.doc.db.asset_count(), assets, "{line}");
        assert_eq!(app.artifact_index().expect("index"), index, "{line}");
        assert_eq!(snapshot(folder), files, "{line}");
    };

    refused(&mut app, MIXDOWN, "no DAW song is open");
    refused(&mut app, LOD, "no model is open");
    refused(&mut app, FEM, "no CAD part is open");

    app.set_active_cad_part(Some(deferred_part()));
    refused(&mut app, FEM, "has no live OCCT solid");
    app.run_script_text("daw_open").expect("open song");
    refused(&mut app, MIXDOWN, "has no tracks");
    // Without sound there is nothing to measure or deliver.
    app.workspace
        .interactive
        .media
        .clips
        .retain(|clip| clip.track == 0);
    refused(&mut app, DELIVERY, "audio clip count 0");
    app.workspace.interactive.media.clips.clear();
    refused(&mut app, DELIVERY, "clip count 0");
    // An image too small for the material bridge.
    app.workspace.interactive.image_doc = Some(ImageDocument::new(2, 2).expect("image"));
    refused(&mut app, "image_live_pbr paint", "PBR texture bridge error");
}

#[test]
fn verbs_need_a_saved_project() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let assets = app.workspace.context.doc.db.asset_count();
    for line in ["image_live_pbr paint", DELIVERY] {
        let error = app.run_script_text(line).expect_err(line);
        assert!(error.contains("save the project first"), "{line}: {error}");
        assert_eq!(app.workspace.context.doc.db.asset_count(), assets, "{line}");
    }
}

#[test]
fn edits_to_the_open_documents_reach_the_artifacts() {
    let dir = Scratch::new("edits");
    let project = dir.project();
    let folder = project.parent().expect("project folder");
    let mut app = app_with_documents(&project);
    let read = |file: &str| {
        fs::read(folder.join("demo_artifacts/live").join(file)).expect("published file")
    };
    let run = |app: &mut DesktopStudioApp, line: &str| {
        app.run_script_text(line)
            .unwrap_or_else(|e| panic!("{line}: {e}"));
    };
    for line in [MIXDOWN, PBR, DELIVERY, LOD] {
        run(&mut app, line);
    }

    // The database holds the bytes that are on disk.
    let index = app.artifact_index().expect("index");
    let groups = [MIXDOWN_FILES, PBR_FILES, DELIVERY_FILES, LOD_FILES];
    assert_eq!(indexed_paths(&index), live_paths(&groups));
    for record in index.records() {
        let db = &app.workspace.context.doc.db;
        let asset = db.get_by_uri(record.uri()).expect("indexed asset");
        let on_disk = fs::read(folder.join(record.path())).expect("indexed file");
        assert_eq!(*asset.payload, on_disk, "{}", record.uri());
    }

    // The painted red and the roughness layer's grey come out as painted.
    let pixel = |file: &str| {
        let (width, height, pixels) = decode_rgba8_png(&read(file)).expect("PNG");
        assert_eq!((width, height), (32, 16));
        pixels[0]
    };
    let close = |a: u8, b: u8| a.abs_diff(b) <= 1;
    let albedo = pixel("image/paint/albedo.png");
    assert!(
        close(albedo[0], 200) && close(albedo[1], 40) && close(albedo[2], 30),
        "{albedo:?}"
    );
    let orm = pixel("image/paint/orm.png");
    assert!(close(orm[1], 64), "{orm:?}");

    let master = read("daw/song/song_master.wav");
    let poster = read("media/reel/reel_poster.png");
    let lod0 = read("dcc/house/lod0.obj");

    app.workspace
        .interactive
        .image_doc
        .as_mut()
        .expect("image")
        .fill_layer_srgb(0, [20, 180, 60, 255])
        .expect("repaint");
    app.media_workspace_mut()
        .expect("media workspace")
        .set_grade(ColorWheelsGrade {
            exposure_stops: 1.0,
            ..ColorWheelsGrade::default()
        })
        .expect("grade");
    run(&mut app, "model_set floors 1");
    app.select_studio(StudioId::Audio);
    run(&mut app, "daw_add_take");
    for line in [MIXDOWN, PBR, DELIVERY, LOD] {
        run(&mut app, line);
    }

    let albedo = pixel("image/paint/albedo.png");
    assert!(close(albedo[1], 180), "{albedo:?}");
    assert_ne!(read("daw/song/song_master.wav"), master);
    // Takes are numbered by track, and the MIDI track is the second one.
    assert!(!read("daw/song/stem_Take_3.wav").is_empty());
    assert_ne!(read("media/reel/reel_poster.png"), poster);
    assert_ne!(read("dcc/house/lod0.obj"), lod0);
    let report = app.check_project_artifacts().expect("check");
    assert!(report.is_clean(), "{report}");
}

#[test]
fn fem_report_states_the_requested_study() {
    let dir = Scratch::new("fem");
    let project = dir.project();
    let folder = project.parent().expect("project folder");
    let mut app = app_with_documents(&project);
    if !is_occt_available() {
        let error = app.run_script_text(FEM).expect_err("needs OCCT");
        assert!(error.contains("has no live OCCT solid"), "{error}");
        assert_eq!(snapshot(folder).len(), 1);
        return;
    }
    app.run_script_text(FEM).expect("study");
    let text = fs::read_to_string(
        folder.join("demo_artifacts/live/cad/bracket/bracket.cad_solid_fem.json"),
    )
    .expect("report");
    let report = parse_json(&text).expect("JSON");
    let field = |path: &[&str]| {
        path.iter().fold(&report, |value, key| {
            value
                .as_object()
                .and_then(|object| object.get(*key))
                .unwrap_or_else(|| panic!("report is missing {path:?}"))
        })
    };
    let string = |value: &str| JsonValue::String(value.to_owned());
    assert_eq!(*field(&["cad", "part_id"]), string("bracket"));
    assert_eq!(*field(&["material", "name"]), string("Steel_1018"));
    let JsonValue::Array(reaction) = field(&["equilibrium", "reaction_force_n"]) else {
        panic!("reaction is not an array");
    };
    let JsonValue::Float(up) = reaction[2] else {
        panic!("reaction is not a number");
    };
    assert!((up - 200.0).abs() < 1e-3, "{up}");
}

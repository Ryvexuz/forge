//! Two real Studio processes share a project and a tiny, private, dependency-free
//! Rust workspace. The test runner never changes its own cwd or Cargo environment.
use crate::scratch;
use foundation::path::Canonical as _;

use agent_api::asset_gen::{AssetGenJobState, FallbackPolicy};
use desktop_studio::{
    DesktopStudioApp as App, StudioSessionData,
    asset_gen::{AssetGenProfileStore, ProviderProfile},
    asset_lineage_bridge::{BundleExportSpec, export_portable_bundle},
    modes_ui::{
        DEV_EDIT_BTN, DEV_FILE_NEXT_BTN, DEV_JMP_ERR_BTN, DEV_LOG_BTN, DEV_RENAME,
        DEV_RUN_CHECK_BTN, DEV_RUN_TEST_BTN, DEV_SAVE_BTN, UiRect, resolve_forge_and_repo_roots,
    },
    project_docs::dev_workspace,
    studio_shell::StudioId,
    win32_host::HostEvent as Event,
};
use foundation::{json::parse_json, sha256::sha256_hex};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

const PHASE: &str = "STUDIO_DEV_GRAPH_JOURNEY";
const WORKSPACE: &str = "[workspace]\nmembers = [\"core/widget\"]\nresolver = \"2\"\n";
const PACKAGE: &str = "[package]\nname = \"widget\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
const LIB: &str = "pub fn draw() -> u8 { 7 }\r\n// TODO tune contrast\n";
const MAIN: &str = r#"fn value() -> u8 { widget::draw() }
fn main() { println!("answer={}", value()); }
#[test] fn accepted_edit() { assert_eq!(value(), 37); }
"#;
const SARIF: &str = "dev/quality/diagnostics.sarif.json";
const CSV: &str = "dev/quality/hotspots.csv";
const SUMMARY: &str = "dev/quality/audit_summary.json";
const SOURCE_URI: &str = "dev://diagnostics/quality/sources/lib.rs";
const SARIF_URI: &str = "dev://diagnostics/quality/diagnostics.sarif.json";
const CSV_URI: &str = "dev://diagnostics/quality/hotspots.csv";
const SUMMARY_URI: &str = "dev://diagnostics/quality/audit_summary.json";
const HERO: &str = "textures://hero/painted_albedo.png";

struct Checkout(PathBuf);
impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn accepted(value: u8) -> String {
    LIB.replace("draw", "render")
        .replace('7', &value.to_string())
}

fn request(app: &mut App, command: &str) -> String {
    let out = app
        .run_script_text(command)
        .unwrap_or_else(|e| panic!("{command}: {e}"));
    assert_eq!(out.queries.len(), 1, "{command}: {out:?}");
    out.queries.into_iter().next().unwrap().1
}

fn field<'s>(reply: &'s str, key: &str) -> &'s str {
    reply
        .split(';')
        .filter_map(|v| v.split_once('='))
        .find(|(name, _)| *name == key)
        .unwrap_or_else(|| panic!("{key} missing in {reply}"))
        .1
}

fn document(app: &App) -> String {
    dev_workspace::capture(app).unwrap().unwrap()
}

fn pixels(app: &App) -> String {
    sha256_hex(app.workspace.interactive.paint.pixels.as_flattened())
}

fn send(app: &mut App, event: Event) {
    assert!(app.handle_event(event).unwrap(), "{event:?}");
}

fn click(app: &mut App, rect: UiRect) {
    let (x, y) = (rect.x + rect.w / 2, rect.y + rect.h / 2);
    for event in [
        Event::Click { x, y },
        Event::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
        Event::ViewportPointerUp,
    ] {
        send(app, event);
    }
}

fn edit_at(app: &mut App, file: &str, row: usize, token: &str) {
    if app.workspace.interactive.dev.show_output {
        click(app, DEV_LOG_BTN);
    }
    if !app.is_dev_text_editing() {
        click(app, DEV_EDIT_BTN);
    }
    assert!(app.is_dev_text_editing());
    let dev = &app.workspace.interactive.dev;
    assert_eq!(dev.files[dev.selected_file_idx], file);
    let col = dev.edit_lines[row].find(token).unwrap();
    let delta = row as isize - dev.cursor_line as isize;
    if delta != 0 {
        send(app, Event::TextCursorMove(delta));
    }
    send(app, Event::TextHome);
    send(app, Event::TextColMove(col as isize));
    assert_eq!(app.workspace.interactive.dev.cursor_col, col);
}

fn run_dev(app: &mut App, button: UiRect, verb: &str) -> String {
    click(app, button);
    assert!(app.dev_cargo_running(), "{}", app.mode_status);
    let start = Instant::now();
    while app.dev_cargo_running() {
        assert!(
            start.elapsed() < Duration::from_secs(90),
            "{}",
            app.mode_status
        );
        thread::sleep(Duration::from_millis(10));
        app.step_and_render().unwrap();
    }
    let dev = &app.workspace.interactive.dev;
    assert_eq!(
        dev.last_command,
        format!("cargo {verb} --offline -p widget")
    );
    dev.last_output_lines.join("\n")
}

fn independent_output(root: &Path, answer: u8) {
    // Use a fresh compiler output directory, not Studio's captured job log.
    let result = Command::new(env!("CARGO"))
        .current_dir(root.join("projects/forge"))
        .env("CARGO_TARGET_DIR", root.join(format!("proof-{answer}")))
        .args(["run", "--quiet", "--locked", "--offline", "-p", "widget"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        String::from_utf8(result.stdout).unwrap().trim(),
        format!("answer={answer}")
    );
}

fn edit_and_build(app: &mut App, src: &Path) {
    send(app, Event::SelectStudio(StudioId::DevSelfHost));
    click(app, DEV_FILE_NEXT_BTN);
    edit_at(app, "src/lib.rs", 0, "7");
    send(app, Event::TextChar('x'));
    click(app, DEV_SAVE_BTN);
    assert_eq!(
        fs::read_to_string(src.join("lib.rs")).unwrap(),
        LIB.replace('7', "x7")
    );
    let log = run_dev(app, DEV_RUN_CHECK_BTN, "check");
    assert_ne!(app.workspace.interactive.dev.last_exit_code.unwrap(), 0);
    assert!(log.contains("E0425") && log.contains("x7"), "{log}");
    click(app, DEV_JMP_ERR_BTN);
    assert!(
        app.mode_status
            .starts_with("jump core/widget/src/lib.rs:1:"),
        "{}",
        app.mode_status
    );
    assert_eq!(
        app.workspace.interactive.dev.cursor_col,
        LIB.find('7').unwrap()
    );
    edit_at(app, "src/lib.rs", 0, "x7");
    send(app, Event::TextColMove(1));
    send(app, Event::TextBackspace);
    send(app, Event::TextChar('3'));
    click(app, DEV_SAVE_BTN);
    let fixed = LIB.replace('7', "37");
    assert_eq!(fs::read_to_string(src.join("lib.rs")).unwrap(), fixed);
    assert!(!app.workspace.interactive.dev.dirty);

    // A real review cannot overwrite a concurrent edit in the last file.
    edit_at(app, "src/lib.rs", 0, "draw");
    let before = document(app);
    for conflict in [true, false] {
        click(app, DEV_RENAME);
        for name in ["draw", "render"] {
            for ch in name.chars() {
                send(app, Event::TextChar(ch));
            }
            send(app, Event::TextEnter);
        }
        let start = Instant::now();
        while app.dev_rename_running() {
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "{}",
                app.mode_status
            );
            thread::sleep(Duration::from_millis(20));
            app.step_and_render().unwrap();
        }
        assert!(app.mode_status.contains("2 of 2"), "{}", app.mode_status);
        app.step_and_render().unwrap();
        send(app, Event::TextEnter);
        assert!(app.mode_status.contains("Confirm"), "{}", app.mode_status);
        let external = format!("// another edit\n{MAIN}");
        if conflict {
            fs::write(src.join("main.rs"), &external).unwrap();
        }
        send(app, Event::TextEnter);
        if conflict {
            assert!(app.mode_status.contains("changed"), "{}", app.mode_status);
            assert_eq!(document(app), before);
            assert_eq!(fs::read_to_string(src.join("lib.rs")).unwrap(), fixed);
            assert_eq!(fs::read_to_string(src.join("main.rs")).unwrap(), external);
            send(app, Event::TextEscape);
            fs::write(src.join("main.rs"), MAIN).unwrap();
        }
    }
    assert!(
        app.mode_status
            .contains("renamed draw -> render in 2 file(s)"),
        "{}",
        app.mode_status
    );
    assert_eq!(
        fs::read_to_string(src.join("lib.rs")).unwrap(),
        accepted(37)
    );
    assert_eq!(
        fs::read_to_string(src.join("main.rs")).unwrap(),
        MAIN.replace("draw", "render")
    );
    let log = run_dev(app, DEV_RUN_TEST_BTN, "test");
    assert_eq!(
        app.workspace.interactive.dev.last_exit_code,
        Some(0),
        "{log}"
    );
    assert!(
        log.contains("accepted_edit ... ok") && log.contains("1 passed"),
        "{log}"
    );
}

fn assign_graph(app: &mut App) {
    let old = pixels(app);
    app.run_script_text("graph_new\ngraph_add image.solid 0 0 0.25\ngraph_add image.invert 100 0\ngraph_connect 0 1 a").unwrap();
    let draft = request(app, "query graph");
    let dev = document(app);
    let err = app.run_script_text("graph_new").unwrap_err();
    assert!(err.contains("assign or abort"), "{err}");
    assert_eq!(request(app, "query graph"), draft);
    assert!(app.run_script_text("graph_assign 99 0").is_err());
    assert_eq!(request(app, "query graph"), draft);
    assert_eq!(document(app), dev);
    assert_eq!(pixels(app), old);
    let err = app.run_script_text("graph_assign 1 0").unwrap_err();
    assert!(err.contains("output blend"), "{err}");
    assert_eq!(request(app, "query graph"), draft);
    assert_eq!(document(app), dev);
    assert_eq!(pixels(app), old);
    app.run_script_text(
        "graph_add image.blend 200 0 0.75\ngraph_connect 0 2 a\ngraph_connect 1 2 b",
    )
    .unwrap();
    let draft = request(app, "query graph");
    app.run_script_text("graph_assign 2 0").unwrap();
    assert_eq!(request(app, "query graph"), draft);
    assert!(!app.unsaved_documents().contains(&"Graph draft"));
    assert_ne!(pixels(app), old);
    let hero = app.workspace.context.doc.db.get_by_uri(HERO).unwrap();
    assert_eq!(sha256_hex(hero.payload.as_slice()), pixels(app));
}

fn check_sources(app: &App) {
    let db = &app.workspace.context.doc.db;
    let main = "dev://diagnostics/quality/sources/main.rs";
    for (uri, saved) in [
        (SOURCE_URI, accepted(37)),
        (main, MAIN.replace("draw", "render")),
    ] {
        let source = db.get_by_uri(uri).unwrap();
        assert_eq!(source.payload.as_slice(), saved.as_bytes());
        assert_eq!(source.metadata["sha256"], sha256_hex(saved.as_bytes()));
    }
    let mut parents = [
        db.get_by_uri(SOURCE_URI).unwrap().id,
        db.get_by_uri(main).unwrap().id,
    ];
    parents.sort();
    for report in [SARIF_URI, CSV_URI] {
        let mut deps = db.dependencies(db.get_by_uri(report).unwrap().id);
        deps.sort();
        assert_eq!(deps, parents);
    }
}

fn export_diagnostics(app: &mut App, artifacts: &Path) {
    let reply = request(app, "dev_diagnostics quality");
    assert_eq!(field(&reply, "files"), "2", "{reply}");
    assert_eq!(field(&reply, "sarif"), SARIF);
    assert_eq!(field(&reply, "hotspots"), CSV);
    assert_eq!(field(&reply, "summary"), SUMMARY);
    let report = fs::read_to_string(artifacts.join(SARIF)).unwrap();
    assert_eq!(field(&reply, "sarif_sha256"), sha256_hex(report.as_bytes()));
    let json = parse_json(&report).unwrap();
    let run = &json.get("runs").unwrap().as_array().unwrap()[0];
    let warning = run
        .get("results")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| {
            entry.get("ruleId").and_then(|rule| rule.as_str()) == Some("style/todo-marker")
        })
        .expect("missing TODO diagnostic for the edited file");
    let loc = warning.get("locations").unwrap().as_array().unwrap()[0]
        .get("physicalLocation")
        .unwrap();
    assert_eq!(
        loc.get("artifactLocation")
            .unwrap()
            .get("uri")
            .unwrap()
            .as_str(),
        Some("lib.rs")
    );
    assert_eq!(
        loc.get("region")
            .unwrap()
            .get("startLine")
            .unwrap()
            .as_i64(),
        Some(2)
    );
    check_sources(app);

    // The shell export command backs up every asset. Explicit asset roots are
    // available through the bundle API. Keep the two reports and their source
    // dependencies, excluding the summary and the unrelated live material.
    let backup = request(
        app,
        &format!("dev_asset_bundle_export backup {SARIF} {CSV} {SUMMARY}"),
    );
    assert_eq!(field(&backup, "artifacts"), "3");
    assert!(field(&backup, "assets").parse::<usize>().unwrap() > 4);
    let db = &app.workspace.context.doc.db;
    let ids = [SARIF_URI, CSV_URI].map(|uri| db.get_by_uri(uri).unwrap().id);
    let spec = BundleExportSpec {
        bundle_id: "review".into(),
        root_asset_ids: Some(ids.to_vec()),
        extra_artifacts: vec![SARIF.into(), CSV.into()],
        ..Default::default()
    };
    let folder = artifacts.join("bundles/review");
    let bundle = export_portable_bundle(db, artifacts, &folder, &spec).unwrap();
    assert_eq!(
        (
            bundle.assets.len(),
            bundle.dependencies.len(),
            bundle.artifacts.len()
        ),
        (4, 4, 2)
    );
    for uri in [SUMMARY_URI, HERO] {
        let omitted = db.get_by_uri(uri).unwrap();
        assert!(!bundle.assets.iter().any(|asset| asset.uri == uri));
        assert!(
            !folder
                .join("payloads")
                .join(sha256_hex(omitted.payload.as_slice()))
                .exists()
        );
    }
    assert!(!folder.join("artifacts").join(SUMMARY).exists());
    for file in [SARIF, CSV] {
        assert_eq!(
            fs::read(artifacts.join(file)).unwrap(),
            fs::read(folder.join("artifacts").join(file)).unwrap()
        );
    }
    fs::write(artifacts.join("expected-manifest"), bundle.manifest_sha256).unwrap();
}

fn author(root: &Path, src: &Path, project: &Path) {
    assert_eq!(fs::read_to_string(src.join("lib.rs")).unwrap(), LIB);
    assert_eq!(fs::read_to_string(src.join("main.rs")).unwrap(), MAIN);
    let mut app = App::new_cpu_preview();
    edit_and_build(&mut app, src);
    app.run_script_text(&format!("project_save_as \"{}\"", project.display()))
        .unwrap();
    for name in [
        "dev_diagnostics",
        "dev_asset_bundle_export",
        "dev_asset_bundle_import",
        "graph_assign",
    ] {
        assert!(request(&mut app, &format!("help {name}")).contains(name));
    }
    assign_graph(&mut app);
    export_diagnostics(&mut app, &src.join("journey_artifacts"));
    let profiles = root.join("asset_gen_profiles.json");
    app.run_script_text(&format!(
        "asset_gen_profiles_load \"{}\"",
        profiles.display()
    ))
    .unwrap();
    assert_eq!(
        app.asset_gen().registry().active_provider_id(),
        Some("local")
    );

    // Persist a subsequent *unsaved* edit. Project save must neither silently
    // build this draft nor replace the source used for the diagnostics.
    send(&mut app, Event::SelectStudio(StudioId::DevSelfHost));
    edit_at(&mut app, "src/lib.rs", 0, "37");
    send(&mut app, Event::TextChar('1'));
    let dev = &app.workspace.interactive.dev;
    assert!(dev.dirty);
    assert_eq!(dev.edit_lines[0], accepted(137).lines().next().unwrap());
    app.run_script_text("project_save").unwrap();
    let data = StudioSessionData::from_text_in(&fs::read_to_string(project).unwrap(), src).unwrap();
    let saved = data.studio_doc(dev_workspace::DOC_KEY).unwrap();
    assert_eq!(saved, document(&app));
    let editor = parse_json(saved).unwrap();
    assert_eq!(
        editor
            .get("loaded")
            .unwrap()
            .get("original")
            .unwrap()
            .as_str(),
        Some(accepted(37).as_str())
    );
    assert_eq!(
        fs::read_to_string(src.join("lib.rs")).unwrap(),
        accepted(37)
    );
    independent_output(root, 37);
    fs::write(root.join("graph"), request(&mut app, "query graph")).unwrap();
    fs::write(root.join("pixels"), pixels(&app)).unwrap();
}

fn unchanged(app: &App, before: &asset_db::AssetDb) {
    let db = &app.workspace.context.doc.db;
    assert_eq!(db.records().count(), before.records().count());
    for old in before.records() {
        assert!(db.get(old.id) == Some(old), "changed {}", old.uri);
        assert_eq!(db.dependencies(old.id), before.dependencies(old.id));
        assert_eq!(db.provenance(old.id), before.provenance(old.id));
    }
}

fn import_diagnostics(app: &mut App, artifacts: &Path) {
    let cmd = "dev_asset_bundle_import review";
    let before = app.workspace.context.doc.db.clone();
    assert!(before.get_by_uri(SOURCE_URI).is_none());
    let dev = document(app);
    let graph = request(app, "query graph");
    let hero = pixels(app);
    let dest = artifacts.join("imported/review");
    let source = artifacts
        .join("bundles/review/payloads")
        .join(sha256_hex(accepted(37).as_bytes()));
    let valid = fs::read(&source).unwrap();
    let mut bad = valid.clone();
    bad[0] ^= 1;
    fs::write(&source, bad).unwrap();
    let error = app.run_script_text(cmd).unwrap_err();
    assert!(error.contains("mismatch"), "{error}");
    assert!(!dest.join(SARIF).exists() && !dest.join(CSV).exists());
    unchanged(app, &before);
    fs::write(&source, valid).unwrap();

    // A different file at the last destination must survive the failed
    // transaction. No preceding file or asset may have been published.
    let occupied = dest.join(CSV);
    fs::create_dir_all(occupied.parent().unwrap()).unwrap();
    let mut foreign = fs::read(artifacts.join(CSV)).unwrap();
    foreign[0] ^= 1;
    fs::write(&occupied, &foreign).unwrap();
    let error = app.run_script_text(cmd).unwrap_err();
    assert!(
        error.contains("mismatch") && error.contains("hotspots.csv"),
        "{error}"
    );
    assert!(!dest.join(SARIF).exists());
    assert_eq!(fs::read(&occupied).unwrap(), foreign);
    unchanged(app, &before);
    assert_eq!(document(app), dev);
    assert_eq!(request(app, "query graph"), graph);
    assert_eq!(pixels(app), hero);
    fs::remove_file(&occupied).unwrap();

    let reply = request(app, cmd);
    for (key, value) in [
        ("assets", "4"),
        ("edges", "4"),
        ("artifacts", "2"),
        ("store_clean", "true"),
    ] {
        assert_eq!(field(&reply, key), value, "{reply}");
    }
    assert_eq!(
        field(&reply, "manifest_sha256"),
        fs::read_to_string(artifacts.join("expected-manifest")).unwrap()
    );
    for (file, uri) in [(SARIF, SARIF_URI), (CSV, CSV_URI)] {
        let expected = fs::read(artifacts.join(file)).unwrap();
        assert_eq!(fs::read(dest.join(file)).unwrap(), expected);
        let loaded = app.workspace.context.doc.db.get_by_uri(uri).unwrap();
        assert_eq!(loaded.payload.as_slice(), expected);
    }
    assert!(!dest.join(SUMMARY).exists());
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(SUMMARY_URI)
            .is_none()
    );
    check_sources(app);
    assert_eq!(document(app), dev);
    assert_eq!(request(app, "query graph"), graph);
    assert_eq!(pixels(app), hero);
}

fn reopen(root: &Path, src: &Path, project: &Path) {
    let mut app = App::new_cpu_preview();
    app.run_script_text(&format!("project_open \"{}\"", project.display()))
        .unwrap();
    let saved = fs::read_to_string(project).unwrap();
    let mut data = StudioSessionData::from_text_in(&saved, src).unwrap();
    let original = document(&app);
    assert_eq!(
        data.studio_doc(dev_workspace::DOC_KEY),
        Some(original.as_str())
    );
    let graph = fs::read_to_string(root.join("graph")).unwrap();
    let hero = fs::read_to_string(root.join("pixels")).unwrap();
    assert_eq!(request(&mut app, "query graph"), graph);
    assert_eq!(pixels(&app), hero);
    assert!(app.unsaved_documents().contains(&"Dev source"));
    assert_eq!(
        app.workspace.interactive.dev.edit_lines[0],
        accepted(137).lines().next().unwrap()
    );
    assert_eq!(
        fs::read_to_string(src.join("lib.rs")).unwrap(),
        accepted(37)
    );

    // A malformed editor payload inside an otherwise valid session must not
    // clear the current draft, project, material or provider selection.
    data.set_studio_doc(dev_workspace::DOC_KEY, "{}".into())
        .unwrap();
    let broken = root.join("malformed.bssession");
    fs::write(&broken, data.to_text()).unwrap();
    let error = app.load_session_from_path(&broken).unwrap_err();
    assert!(error.contains(dev_workspace::DOC_KEY), "{error}");
    assert_eq!(app.project_path().as_deref(), Some(project));
    assert_eq!(request(&mut app, "query graph"), graph);
    assert_eq!(pixels(&app), hero);
    assert_eq!(document(&app), original);
    assert_eq!(
        app.asset_gen().registry().active_provider_id(),
        Some("local")
    );
    assert_eq!(app.asset_gen().fallback_policy(), FallbackPolicy::Strict);
    import_diagnostics(&mut app, &src.join("journey_artifacts"));

    // The loopback adapter passes health, then disconnects during generation.
    let db = app.workspace.context.doc.db.clone();
    fs::write(root.join("explicit-submit"), b"ready").unwrap();
    let error = app
        .run_script_text("asset_gen_generate 32 32 9 steel panel")
        .unwrap_err();
    let [failed] = app.asset_gen().jobs() else {
        panic!("unexpected job count: {error}")
    };
    assert_eq!(failed.state, AssetGenJobState::Failed);
    assert_eq!(failed.provider_id, "local");
    assert!(failed.error.is_some() && failed.artifacts.is_empty());
    assert!(error.contains(&failed.message), "{error}");
    assert!(
        app.run_script_text("asset_gen_import last 0 material_texture")
            .is_err()
    );
    assert!(app.asset_gen().imported_assets().is_empty());
    assert!(!src.join("asset_gen").exists());
    unchanged(&app, &db);
    assert_eq!(document(&app), original);
    assert_eq!(pixels(&app), hero);
    assert_eq!(fs::read_to_string(project).unwrap(), saved);

    // Source save is explicit. Its new build changes, but the imported report
    // and both of its pinned source dependencies keep the earlier revision.
    send(&mut app, Event::SelectStudio(StudioId::DevSelfHost));
    click(&mut app, DEV_SAVE_BTN);
    assert!(!app.unsaved_documents().contains(&"Dev source"));
    assert_eq!(
        fs::read_to_string(src.join("lib.rs")).unwrap(),
        accepted(137)
    );
    click(&mut app, DEV_FILE_NEXT_BTN);
    edit_at(&mut app, "src/main.rs", 2, "37");
    send(&mut app, Event::TextChar('1'));
    click(&mut app, DEV_SAVE_BTN);
    assert_eq!(
        fs::read_to_string(src.join("main.rs")).unwrap(),
        MAIN.replace("draw", "render").replace("37", "137")
    );
    let log = run_dev(&mut app, DEV_RUN_TEST_BTN, "test");
    assert_eq!(
        app.workspace.interactive.dev.last_exit_code,
        Some(0),
        "{log}"
    );
    assert!(
        log.contains("accepted_edit ... ok") && log.contains("1 passed"),
        "{log}"
    );
    independent_output(root, 137);
    check_sources(&app);
}

fn serve(listener: TcpListener, root: PathBuf) -> Vec<String> {
    let mut calls = Vec::new();
    for result in listener.incoming() {
        let mut stream = result.unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 {
            break; // Parent closes the fixture after both children have exited.
        }
        assert!(
            root.join("explicit-submit").exists(),
            "implicit provider call: {line}"
        );
        let request = line
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        let mut len = 0;
        for header in reader.by_ref().lines() {
            let header = header.unwrap();
            if header.is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                len = value.trim().parse().unwrap();
            }
        }
        let mut body = String::new();
        reader.take(len).read_to_string(&mut body).unwrap();
        match request.as_str() {
            "GET /health" => {
                let reply = r#"{"status":"healthy"}"#;
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
            }
            "POST /v1/generate_image" => {
                assert!(body.contains("steel panel"), "{body}");
                // Close this connection without sending a response.
            }
            _ => panic!("unexpected provider operation {request}"),
        }
        calls.push(request);
    }
    calls
}

#[test]
fn dev_graph_journey() {
    if let Ok(phase) = env::var(PHASE) {
        let root = env::current_dir().unwrap().canonical().unwrap();
        let forge = root.join("projects/forge");
        assert_eq!(resolve_forge_and_repo_roots().unwrap().0, forge);
        assert_eq!(
            fs::read_to_string(forge.join("Cargo.toml")).unwrap(),
            WORKSPACE
        );
        let package = forge.join("core/widget");
        assert_eq!(
            fs::read_to_string(package.join("Cargo.toml")).unwrap(),
            PACKAGE
        );
        let src = package.join("src");
        let project = src.join("journey.bssession");
        match phase.as_str() {
            "author" => author(&root, &src, &project),
            "reopen" => reopen(&root, &src, &project),
            _ => panic!("unknown test phase"),
        }
        fs::write(root.join(phase), b"complete").unwrap();
        return;
    }

    let checkout = Checkout(scratch::create_dir(env::temp_dir(), "studio-dev-graph"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&checkout.0, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let root = checkout.0.canonical().unwrap();
    let forge = root.join("projects/forge");
    let src = forge.join("core/widget/src");
    fs::create_dir_all(&src).unwrap();
    fs::write(forge.join("Cargo.toml"), WORKSPACE).unwrap();
    fs::write(forge.join("core/widget/Cargo.toml"), PACKAGE).unwrap();
    fs::write(src.join("lib.rs"), LIB).unwrap();
    fs::write(src.join("main.rs"), MAIN).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    AssetGenProfileStore {
        providers: vec![
            ProviderProfile::offline(),
            ProviderProfile::diffusers_http("local", "Owned loopback", format!("http://{addr}")),
        ],
        fallback: FallbackPolicy::Strict,
        active: Some("local".into()),
        ..AssetGenProfileStore::offline_default()
    }
    .save_to_project_dir(&root)
    .unwrap();
    let dir = root.clone();
    let worker = thread::spawn(move || serve(listener, dir));
    let mut completed = Vec::new();
    for phase in ["author", "reopen"] {
        let result = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                &crate::child_test::exact(module_path!(), "dev_graph_journey"),
                "--nocapture",
            ])
            .current_dir(&root)
            .env(PHASE, phase)
            .env("FORGE_SCRATCH_DIR", &root)
            .env("CARGO_TARGET_DIR", root.join("studio-target"))
            .env("CARGO_HOME", root.join("cargo-home"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_BUILD_JOBS", "1")
            .env("CARGO_TERM_COLOR", "never")
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .env_remove("CARGO_BUILD_TARGET")
            .env_remove("CARGO_MAKEFLAGS")
            .env_remove("RUSTC_WRAPPER")
            .env_remove("RUSTC_WORKSPACE_WRAPPER")
            .status();
        if !result.is_ok_and(|code| code.success()) || !root.join(phase).is_file() {
            break;
        }
        completed.push(phase);
    }
    drop(TcpStream::connect_timeout(&addr, Duration::from_secs(2)));
    let calls = worker.join().unwrap();
    assert_eq!(completed, ["author", "reopen"]);
    assert_eq!(calls, ["GET /health", "POST /v1/generate_image"]);
}

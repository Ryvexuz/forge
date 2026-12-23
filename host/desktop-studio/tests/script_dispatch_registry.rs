//! `run_script_text` routes lines through the verb registry and tokenizes them
//! with the quoting lexer. The `legacy_*` tests pin results and messages that
//! scripts already relied on before the registry; they hold for both dispatchers.

#[path = "../src/verb_registry.rs"]
mod verb_registry;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use desktop_studio::DesktopStudioApp;
use desktop_studio::studio_shell::ScriptOutput;
use verb_registry::{VERBS, find, validate_unique};

/// Fresh directory whose name contains a space, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forge script dispatch {}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(app: &mut DesktopStudioApp, script: &str) -> ScriptOutput {
    app.run_script_text(script)
        .unwrap_or_else(|e| panic!("{script}: {e}"))
}

fn fail(app: &mut DesktopStudioApp, script: &str) -> String {
    match app.run_script_text(script) {
        Ok(out) => panic!("{script} succeeded: {out:?}"),
        Err(e) => e,
    }
}

fn query(app: &mut DesktopStudioApp, subject: &str) -> String {
    let out = run(app, &format!("query {subject}"));
    assert_eq!(out.queries.len(), 1, "{subject}");
    assert_eq!(out.queries[0].0, subject);
    out.queries[0].1.clone()
}

fn payload(app: &DesktopStudioApp, uri: &str) -> String {
    let record = app.workspace.context.doc.db.get_by_uri(uri).expect(uri);
    String::from_utf8(record.payload.to_vec()).unwrap()
}

fn quoted(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

#[test]
fn every_registered_verb_reaches_its_handler() {
    validate_unique(VERBS).unwrap();
    let mut app = DesktopStudioApp::new();
    for spec in VERBS {
        // A variadic verb would accept the surplus arguments and run.
        if spec.usage.contains("...") {
            continue;
        }
        for name in std::iter::once(&spec.name).chain(spec.aliases) {
            let error = fail(&mut app, &format!("{name} zz zz zz zz zz zz zz zz zz"));
            // These two have always reported a wrong argument count this way.
            let expected_unknown = matches!(*name, "load_session" | "checkpoint_session");
            assert_eq!(
                error.contains("unknown command"),
                expected_unknown,
                "{name}: {error}"
            );
        }
    }
}

#[test]
fn legacy_verbs_across_waves_keep_their_handlers() {
    let mut app = DesktopStudioApp::new();
    for (line, expected) in [
        ("cad_sketch_cam", "cad_sketch_cam"),
        ("sim_field_study a b c", "sim_field_study"),
        ("sim_control_study a", "sim_control_study"),
        ("audio_spectral ../x", "name"),
        ("sim_fluid ../x", "name"),
        ("fluid_sim_bridge ../x", "name"),
        ("workflow_run", "usage: workflow_run <manifest.json>"),
        ("workflow_run_cached a", "workflow_run_cached"),
        ("workflow_diff a", "workflow_diff"),
        ("workflow_schedule", "workflow_schedule"),
        ("workflow_catalog ../x", "name"),
        ("media_deliver", "media_deliver"),
    ] {
        let error = fail(&mut app, line);
        assert!(error.starts_with("script line 1: "), "{line}: {error}");
        assert!(error.contains(expected), "{line}: {error}");
        assert!(!error.contains("unknown command"), "{line}: {error}");
    }
    // Four tokens select the graded diff, three the plain one; both read files.
    for line in [
        "workflow_diff n no_a.json no_b.json",
        "workflow_diff no_a.json no_b.json",
    ] {
        assert!(fail(&mut app, line).contains("no_a.json"), "{line}");
    }
}

#[test]
fn legacy_script_results_are_unchanged() {
    let mut app = DesktopStudioApp::new();
    let out = run(
        &mut app,
        "# header\n\n   \t\r\n  set_biome\tvolcanic  \r\n    # it's an \"unclosed comment\n\
         set_nodegraph 0.25 0.75\nswitch_mode cad\nset_theme daylight\n\
         query biome\nquery mode\nquery theme\nquery project\nquery key F1\n\
         run_studio EDA\nquery eda\nquery graph\ngraph_kinds",
    );
    assert_eq!(out.executed_commands, 13);
    let keys: Vec<_> = out.queries.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        [
            "biome",
            "mode",
            "theme",
            "project",
            "key F1",
            "eda",
            "graph",
            "graph_kinds"
        ]
    );
    let values: Vec<_> = out.queries.iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(values[..3], ["volcanic", "cad", "daylight"]);
    assert!(values[3].starts_with("path=untitled;unsaved="));
    assert_eq!(values[4], "switch_model");
    assert!(values[5].starts_with("HEADER2 layer="));
    assert!(query(&mut app, "nodegraph").starts_with("blend=0.25;solid=0.75;evals="));
}

#[test]
fn legacy_error_messages_are_unchanged() {
    let mut app = DesktopStudioApp::new();
    for (script, expected) in [
        (
            "set_biome",
            "script line 1: usage: set_biome <alpine|forest|volcanic>",
        ),
        (
            "\n# c\nset_nodegraph 1",
            "script line 3: usage: set_nodegraph <blend> <solid>",
        ),
        ("set_nodegraph x 1", "script line 1: bad blend 'x'"),
        ("set_nodegraph 1 y", "script line 1: bad solid 'y'"),
        (
            "set_nodegraph NaN 1",
            "script line 1: nonfinite graph parameters",
        ),
        ("save_session", "script line 1: usage: save_session <path>"),
        (
            "package_game a b",
            "script line 1: usage: package_game <dir>",
        ),
        (
            "query",
            "script line 1: script line 1: usage: query <subject> [arg]",
        ),
        (
            "query nope",
            "script line 1: script line 1: unknown query 'nope'",
        ),
        (
            "\nswitch_mode",
            "script line 2: script line 1: usage: switch_mode <mode>",
        ),
        (
            "load_session",
            "script line 1: script line 1: unknown command 'load_session'",
        ),
        (
            "checkpoint_session a b",
            "script line 1: script line 1: unknown command 'checkpoint_session'",
        ),
        (
            "project_open",
            "script line 1: usage: project_open (project_new | project_open <path> | \
             project_save | project_save_as <path>)",
        ),
        (
            "study_show",
            "script line 1: Switch to CAD outside playtest for study commands",
        ),
        (
            "eda_clear",
            "script line 1: Switch to EDA before editing the board",
        ),
        (
            "daw_bogus a  b",
            "script line 1: unknown DAW command: daw_bogus a  b",
        ),
    ] {
        assert_eq!(fail(&mut app, script), expected, "{script:?}");
    }
}

#[test]
fn legacy_unknown_verbs_name_the_verb_and_line() {
    let mut app = DesktopStudioApp::new();
    for verb in ["no_such_verb", "workflow_bogus", "Set_Biome", "\"query\""] {
        assert_eq!(find(verb), None);
        for rest in ["", " a b", " \"unclosed", " # note"] {
            assert_eq!(
                fail(&mut app, &format!("set_biome alpine\n\n{verb}{rest}")),
                format!("script line 3: script line 1: unknown command '{verb}'")
            );
        }
    }
    // Editors still report unknown verbs with their prefix.
    run(&mut app, "run_studio eda");
    assert_eq!(
        fail(&mut app, "eda_bogus"),
        "script line 1: Unknown EDA command"
    );
    for verb in ["graph_bogus", "math_graph_bogus", "asset_gen_bogus"] {
        let error = fail(&mut app, verb);
        assert!(error.starts_with("script line 1: "), "{error}");
        assert!(!error.contains("unknown command"), "{error}");
    }
}

#[test]
fn legacy_free_text_keeps_quotes_and_hashes() {
    let mut app = DesktopStudioApp::new();
    for (uri, text) in [
        ("asset://t/json", r##"{"a": "b", 'c': "#ff00ff"}"##),
        ("asset://t/color", "tint #ff00ff # not a comment"),
        ("asset://t/open", "\"unclosed '90s text"),
        ("asset://t/quoted", "\"hello world\""),
    ] {
        run(&mut app, &format!("create_asset {uri} generic {text}"));
        assert_eq!(payload(&app, uri), text);
    }
}

#[test]
fn legacy_line_paths_accept_spaces_unquoted() {
    let scratch = Scratch::new();
    let mut app = DesktopStudioApp::new();
    run(&mut app, "run_studio eda");
    let board = scratch.path("my  board #1.bspcb");
    run(&mut app, &format!("eda_save {}", board.display()));
    assert!(board.is_file());
    run(&mut app, &format!("eda_open {}", board.display()));

    run(&mut app, "switch_mode cad\nstudy_show\nstudy_new");
    let study = scratch.path("my study.bs");
    run(&mut app, &format!("study_save {}", study.display()));
    assert!(study.is_file());
}

#[test]
fn legacy_study_panel_holds_other_verbs() {
    let mut app = DesktopStudioApp::new();
    run(&mut app, "switch_mode cad\nstudy_show");
    for line in ["set_biome alpine", "no_such_verb", "eda_clear"] {
        assert_eq!(
            fail(&mut app, line),
            "script line 1: use study_hide to return to CAD first"
        );
    }
    run(&mut app, "query biome\nstudy_hide\nset_biome alpine");
    assert_eq!(query(&mut app, "biome"), "alpine");
}

#[test]
fn quoted_session_and_project_paths_keep_spaces() {
    let scratch = Scratch::new();
    let mut app = DesktopStudioApp::new();
    let session = scratch.path("saved session.bs");
    let project = scratch.path("it's a project.bs");
    run(
        &mut app,
        &format!(
            "set_biome volcanic\nsave_session {}  # trailing note\nproject_save_as {}",
            quoted(&session),
            quoted(&project)
        ),
    );
    assert!(session.is_file());
    assert!(project.is_file());

    let mut reopened = DesktopStudioApp::new();
    run(
        &mut reopened,
        &format!("load_session '{}'", session.display()),
    );
    assert_eq!(query(&mut reopened, "biome"), "volcanic");
    run(&mut reopened, &format!("project_open {}", quoted(&project)));
    assert!(query(&mut reopened, "project").contains("it's a project.bs"));
}

#[test]
fn quoted_line_paths_drop_their_quotes() {
    let scratch = Scratch::new();
    let mut app = DesktopStudioApp::new();
    run(&mut app, "run_studio eda");
    let board = scratch.path("quoted  board.bspcb");
    run(&mut app, &format!("eda_save {} # note", quoted(&board)));
    assert!(board.is_file());
    let count = fs::read_dir(&scratch.0).unwrap().count();
    for line in [
        format!("eda_save {} extra", quoted(&board)),
        "eda_save \"\"".to_string(),
    ] {
        assert_eq!(
            fail(&mut app, &line),
            "script line 1: usage: eda_save [path]"
        );
    }
    assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), count);
}

#[test]
fn escaped_quotes_reach_the_handler_unescaped() {
    let mut app = DesktopStudioApp::new();
    assert_eq!(
        fail(&mut app, r#"set_nodegraph "a \"b\" c" 1"#),
        r#"script line 1: bad blend 'a "b" c'"#
    );
    assert_eq!(
        fail(&mut app, r#"set_nodegraph "C:\dir\\" 1"#),
        r"script line 1: bad blend 'C:\dir\'"
    );
}

#[test]
fn quoted_plain_words_and_trailing_comments_work_for_fixed_verbs() {
    let mut app = DesktopStudioApp::new();
    let out = run(
        &mut app,
        "set_biome \"forest\" # pick one\nswitch_mode 'cad'\nquery \"biome\"\n\
         query mode # shell query\nstudy_show # go's",
    );
    assert_eq!(out.executed_commands, 5);
    assert_eq!(
        out.queries,
        [
            ("biome".to_string(), "forest".to_string()),
            ("mode".to_string(), "cad".to_string())
        ]
    );
}

#[test]
fn lexer_errors_report_the_script_line_and_column() {
    let mut app = DesktopStudioApp::new();
    assert_eq!(
        fail(&mut app, "set_biome alpine\n  save_session \"a b"),
        "script line 2: unterminated \" quote at column 16"
    );
    assert_eq!(
        fail(&mut app, "save_session \"a b\"c"),
        "script line 1: expected a space after the closing quote at column 19"
    );
}

#[test]
fn spaced_arguments_are_refused_where_the_handler_would_split_them() {
    let mut app = DesktopStudioApp::new();
    for (line, argument) in [
        ("rebind_key \"Ctrl K\" undo", "Ctrl K"),
        ("query key \"Ctrl K\"", "Ctrl K"),
        ("set_theme \"\"", ""),
        ("daw_save \"my song.daw\"", "my song.daw"),
    ] {
        let verb = line.split(' ').next().unwrap();
        assert_eq!(
            fail(&mut app, line),
            format!(
                "script line 1: {verb} does not accept the empty or spaced argument '{argument}'"
            )
        );
    }
}

#[test]
fn switch_mode_help_names_the_modes_that_the_shell_accepts() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let help = run(&mut app, "help switch_mode\nhelp run_studio\nhelp query");
    let modes = &help.queries[0].1;
    assert!(!modes.contains("sim_analysis"));
    assert!(help.queries[1].1.contains("sim_analysis"));
    assert!(help.queries[2].1.contains("query mode"));
    for name in [
        "model", "paint", "engine", "edit", "cad", "media", "audio", "sim", "dev", "eda", "geo",
    ] {
        assert!(
            modes
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word == name),
            "{modes}"
        );
        run(&mut app, &format!("switch_mode {name}"));
        assert_eq!(query(&mut app, "mode"), name);
    }
    assert!(fail(&mut app, "switch_mode sim_analysis").contains("unknown mode 'sim_analysis'"));
    assert!(fail(&mut app, "switch_mode").contains("usage: switch_mode <mode>"));
}

#[test]
fn scripted_step_is_the_edited_part_at_the_exact_quoted_destination() {
    use brep_kernel::occt_native::OcctShape;
    let dir = Scratch::new();
    let path = dir.path("it's the edited part.step");
    let line = format!("cad_part_export_step {}", quoted(&path));
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert!(!fail(&mut app, &line).is_empty());
    assert!(!path.exists());
    app.workspace.interactive.cad.dims_m = [0.125, 0.03125, 0.0625];
    app.workspace.interactive.cad.fillet_r_m = 0.00390625;
    run(&mut app, "cad_new occt_chamfered_block\ncad_edit h 52.875");
    let reply = run(&mut app, &line);
    assert_eq!(reply.executed_commands, 1);
    assert_eq!(reply.queries[0].0, "cad_part_export_step");
    assert!(reply.queries[0].1.contains("STEP"));
    let result = OcctShape::from_step_file(&path, true).unwrap();
    assert_eq!(result.file_unit, "millimetre");
    let props = result.shape.mass_properties().unwrap();
    let expected = (125.0 * 62.5 - 2.0 * 3.90625_f64.powi(2)) * 52.875;
    assert!((props.volume_mm3 - expected).abs() < 1e-4);
    assert!((props.bbox_max[2] - props.bbox_min[2] - 52.875).abs() < 1e-4);
    let bytes = fs::read(&path).unwrap();
    run(&mut app, "cad_undo");
    assert!(fail(&mut app, &line).contains("refusing to overwrite"));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let missing = dir.path("missing/part.step");
    assert!(
        !fail(
            &mut app,
            &format!("cad_part_export_step {}", quoted(&missing))
        )
        .is_empty()
    );
    assert!(!dir.path("missing").exists());
    assert_eq!(app.last_step_export_path.as_ref(), Some(&path));
    assert!(app.cad_workspace().unwrap().can_redo());
}

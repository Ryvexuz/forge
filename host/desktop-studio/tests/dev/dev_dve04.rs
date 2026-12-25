//! DVE04: Dev Studio self-host loop on an isolated Git checkout (GAP-11).
//!
//! Edit -> async `cargo test` fails -> jump to the compile error -> fix -> async
//! `cargo test` passes -> Go to Definition -> Safe Rename (comments and strings
//! untouched, `cargo test` still green) -> build the `--bin` target and debug to
//! a breakpoint -> inspect `git diff` -> bookmark -> reopen in a fresh process
//! with no lost state. Every step drives the real Studio, Cargo, Git and lldb-dap.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp,
    debug_panel::{BREAK_RUN, LEAVE},
    modes_ui::{ModeUiAction, UiRect},
    studio_shell::StudioId,
    win32_host::HostEvent,
};
use std::{
    env, fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

const CHILD: &str = "STUDIO_DVE04_PHASE";
const TEST: &str = "dve04_isolated_checkout_edit_fix_test_debug_diff_bookmark";

const LIB: &str = r#"// Widget math: scale_value doubles its input.
pub fn scale_value(v: i32) -> i32 {
    let doubled = v * 2;
    doubled
}

#[cfg(test)]
mod tests {
    #[test]
    fn scales() {
        assert_eq!(super::scale_value(4), 8, "scale_value(4)");
    }
}
"#;

const MAIN: &str = r#"fn main() {
    let input = 20;
    let result = widget::scale_value(input);
    println!("scale_value={result}");
}
"#;

const IT: &str = r#"// Integration: scale_value from outside the crate.
#[test]
fn it_scales() {
    assert_eq!(widget::scale_value(3), 6);
}
"#;

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args([
            "-c",
            "user.name=DVE04",
            "-c",
            "user.email=dve04@example.invalid",
        ])
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn dve04_isolated_checkout_edit_fix_test_debug_diff_bookmark() {
    if env::var_os(CHILD).is_none() {
        let dir = scratch::create_dir(foundation::native::resolve_scratch_dir(None), "dve04");
        let root = dir.join("projects/forge");
        let pkg = root.join("core/widget");
        fs::create_dir_all(pkg.join("src")).unwrap();
        fs::create_dir_all(pkg.join("tests")).unwrap();
        fs::create_dir_all(dir.join("build")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"core/widget\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        fs::write(
            pkg.join("Cargo.toml"),
            "[package]\nname = \"widget\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(pkg.join("src/lib.rs"), LIB).unwrap();
        fs::write(pkg.join("src/main.rs"), MAIN).unwrap();
        fs::write(pkg.join("tests/it.rs"), IT).unwrap();
        fs::write(root.join(".gitignore"), "/target\n").unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "baseline"]);
        for phase in ["edit", "reopen"] {
            let status = Command::new(env::current_exe().unwrap())
                .current_dir(&dir)
                .env(CHILD, phase)
                .env("FORGE_SCRATCH_DIR", &dir)
                .env("CARGO_TARGET_DIR", dir.join("build"))
                .env("CARGO_BUILD_JOBS", "2")
                .args([
                    "--exact",
                    &crate::child_test::exact(module_path!(), TEST),
                    "--nocapture",
                    "--test-threads=1",
                ])
                .status()
                .unwrap();
            assert!(status.success(), "DVE04 phase {phase} failed");
        }
        return;
    }
    let here = env::current_dir().unwrap();
    assert_eq!(here, Path::new(&env::var_os("FORGE_SCRATCH_DIR").unwrap()));
    let root = here.join("projects/forge");
    match env::var(CHILD).unwrap().as_str() {
        "edit" => edit_phase(&root),
        "reopen" => reopen_phase(&root),
        other => panic!("unknown phase {other}"),
    }
}

fn app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::DevSelfHost);
    app
}

fn open(app: &mut DesktopStudioApp, file: &str) {
    let dev = &app.workspace.interactive.dev;
    let target = dev.files.iter().position(|f| f == file).expect(file);
    while app.workspace.interactive.dev.selected_file_idx != target {
        app.execute_mode_ui_action(ModeUiAction::DevNextFile)
            .unwrap();
    }
    assert_eq!(
        app.workspace.interactive.dev.files[app.workspace.interactive.dev.selected_file_idx],
        file
    );
}

/// Starts a background Cargo test and keeps rendering frames until it finishes.
fn cargo_test(app: &mut DesktopStudioApp) -> String {
    app.execute_mode_ui_action(ModeUiAction::DevRunTest)
        .unwrap();
    assert!(app.dev_cargo_running(), "{}", app.mode_status);
    assert!(
        app.mode_status.contains("background"),
        "{}",
        app.mode_status
    );
    assert!(
        app.execute_mode_ui_action(ModeUiAction::DevRunTest)
            .unwrap_err()
            .contains("already running")
    );
    let start = Instant::now();
    let mut frames = 0u32;
    while app.dev_cargo_running() {
        // The UI thread keeps presenting frames while Cargo runs on the pool.
        app.step_and_render().unwrap();
        frames += 1;
        assert!(
            start.elapsed() < Duration::from_secs(600),
            "cargo test hung"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(frames > 1, "cargo ran on the UI thread");
    app.mode_status.clone()
}

fn goto_line(app: &mut DesktopStudioApp, line: usize) {
    let dev = &mut app.workspace.interactive.dev;
    dev.move_cursor(line as isize - dev.cursor_line as isize);
    dev.cursor_home();
    assert_eq!((dev.cursor_line, dev.cursor_col), (line, 0));
}

fn type_text(app: &mut DesktopStudioApp, text: &str) {
    for ch in text.chars() {
        app.workspace.interactive.dev.insert_char(ch);
    }
}

fn click(app: &mut DesktopStudioApp, button: UiRect) {
    let (x, y) = (button.x + button.w / 2, button.y + button.h / 2);
    for event in [
        HostEvent::Click { x, y },
        HostEvent::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
        HostEvent::ViewportPointerUp,
    ] {
        assert!(app.handle_event(event).unwrap());
    }
}

fn edit_phase(root: &Path) {
    let lib = root.join("core/widget/src/lib.rs");
    let mut a = app();
    {
        let dev = &a.workspace.interactive.dev;
        assert_eq!(dev.crates, ["core/widget"]);
        assert_eq!(
            dev.files,
            ["Cargo.toml", "src/lib.rs", "src/main.rs", "tests/it.rs"]
        );
    }

    // 1. Edit: break the build and save.
    open(&mut a, "src/lib.rs");
    goto_line(&mut a, 3);
    assert_eq!(a.workspace.interactive.dev.edit_lines[3], "    doubled");
    a.workspace.interactive.dev.cursor_end();
    a.workspace.interactive.dev.toggle_editing();
    type_text(&mut a, " + missing_offset");
    a.execute_mode_ui_action(ModeUiAction::DevSaveFile).unwrap();
    assert!(
        fs::read_to_string(&lib)
            .unwrap()
            .contains("doubled + missing_offset")
    );
    a.step_and_render().unwrap();
    // The code-editor mirror tracks the saved edit buffer.
    assert!(
        a.workspace
            .interactive
            .dev
            .code
            .text()
            .contains("doubled + missing_offset")
    );

    // 2. Async cargo test fails; jump to the compile error.
    let status = cargo_test(&mut a);
    assert_eq!(
        status, "test exit 101",
        "{:?}",
        a.workspace.interactive.dev.last_output_lines
    );
    a.workspace.interactive.dev.cursor_line = 0;
    a.workspace.interactive.dev.cursor_col = 0;
    a.execute_mode_ui_action(ModeUiAction::DevJumpError)
        .unwrap();
    assert!(
        a.mode_status.starts_with("jump core/widget/src/lib.rs:4:"),
        "{}",
        a.mode_status
    );
    let dev = &a.workspace.interactive.dev;
    assert_eq!(dev.files[dev.selected_file_idx], "src/lib.rs");
    assert_eq!(dev.cursor_line, 3);
    assert_eq!(
        &dev.edit_lines[3][dev.cursor_col..],
        "missing_offset",
        "cursor on the unresolved name"
    );

    // 3. Fix, save, async cargo test passes.
    a.workspace.interactive.dev.cursor_end();
    for _ in 0.." + missing_offset".len() {
        a.workspace.interactive.dev.backspace();
    }
    a.execute_mode_ui_action(ModeUiAction::DevSaveFile).unwrap();
    assert_eq!(fs::read_to_string(&lib).unwrap(), LIB);
    let status = cargo_test(&mut a);
    assert_eq!(
        status, "test exit 0",
        "{:?}",
        a.workspace.interactive.dev.last_output_lines
    );
    assert!(
        a.workspace
            .interactive
            .dev
            .last_output_lines
            .iter()
            .any(|l| l.contains("test it_scales ... ok"))
    );
    assert!(
        a.bg_pool
            .snapshot()
            .iter()
            .all(|job| !job.label.starts_with("dev cargo")),
        "finished Dev jobs are reaped from the pool"
    );

    // 4. Go to Definition from the binary into the library.
    if a.workspace.interactive.dev.editing {
        a.workspace.interactive.dev.toggle_editing();
    }
    open(&mut a, "src/main.rs");
    assert_eq!(
        a.workspace.interactive.dev.find_next("scale_value("),
        Some(2)
    );
    a.execute_mode_ui_action(ModeUiAction::DevGoToDefinition)
        .unwrap();
    assert!(
        a.mode_status
            .starts_with("def scale_value core/widget/src/lib.rs:2:8"),
        "{}",
        a.mode_status
    );
    let dev = &a.workspace.interactive.dev;
    assert_eq!(dev.files[dev.selected_file_idx], "src/lib.rs");
    assert_eq!((dev.cursor_line, dev.cursor_col), (1, 7));

    // 5. Safe Rename through the FIND box; comments and strings stay verbatim.
    a.workspace.interactive.dev.search_query = "scale_by_two".into();
    a.execute_mode_ui_action(ModeUiAction::DevSafeRename)
        .unwrap();
    assert_eq!(
        a.mode_status,
        "renamed scale_value -> scale_by_two in 3 file(s)"
    );
    let lib_text = fs::read_to_string(&lib).unwrap();
    let main_text = fs::read_to_string(root.join("core/widget/src/main.rs")).unwrap();
    let it_text = fs::read_to_string(root.join("core/widget/tests/it.rs")).unwrap();
    assert_eq!(
        lib_text,
        LIB.replace("pub fn scale_value", "pub fn scale_by_two")
            .replace("super::scale_value(4)", "super::scale_by_two(4)")
    );
    assert!(lib_text.contains("// Widget math: scale_value doubles its input."));
    assert!(lib_text.contains("\"scale_value(4)\""));
    assert_eq!(
        main_text,
        MAIN.replace("widget::scale_value(input)", "widget::scale_by_two(input)")
    );
    assert!(main_text.contains("\"scale_value={result}\""));
    assert_eq!(
        it_text,
        IT.replace("widget::scale_value(3)", "widget::scale_by_two(3)")
    );
    assert_eq!(
        a.workspace.interactive.dev.edit_lines[1],
        "pub fn scale_by_two(v: i32) -> i32 {"
    );
    let status = cargo_test(&mut a);
    assert_eq!(
        status, "test exit 0",
        "{:?}",
        a.workspace.interactive.dev.last_output_lines
    );

    // 6. Build the binary target and debug to a breakpoint.
    open(&mut a, "src/main.rs");
    assert_eq!(a.workspace.interactive.dev.find_next("println!"), Some(3));
    match debugger_profiler::resolve_lldb_dap_dir() {
        Ok(dir) if debugger_profiler::lldb_dap_executable(&dir).is_file() => {
            a.execute_mode_ui_action(ModeUiAction::DevBuildDebug)
                .unwrap();
            assert!(
                a.mode_status.starts_with("Built widget bin widget"),
                "{}",
                a.mode_status
            );
            assert!(a.debug_view().is_some());
            assert_eq!(a.workspace.interactive.dev.cursor_line, 3);
            click(&mut a, BREAK_RUN);
            let start = Instant::now();
            while a.debug_view().unwrap().busy {
                a.step_and_render().unwrap();
                assert!(start.elapsed() < Duration::from_secs(30), "debugger stuck");
                std::thread::sleep(Duration::from_millis(25));
            }
            let view = a.debug_view().unwrap();
            assert_eq!(view.stopped_line, Some(4), "{}", view.status);
            assert!(
                view.status.starts_with("breakpoint at line 4"),
                "{}",
                view.status
            );
            assert!(
                view.locals.contains(&("result".into(), "40".into())),
                "{:?}",
                view.locals
            );
            assert!(
                view.locals.contains(&("input".into(), "20".into())),
                "{:?}",
                view.locals
            );
            click(&mut a, LEAVE);
            assert!(a.debug_view().is_none());
        }
        other => eprintln!(
            "DVE04: lldb-dap is not staged ({other:?}); stage it with scripts/stage_linux_native.py \
             to run the debug step. Every other DVE04 step ran."
        ),
    }

    // 7. Inspect git diff of the renamed library.
    open(&mut a, "src/lib.rs");
    a.execute_mode_ui_action(ModeUiAction::DevDiff).unwrap();
    let out = &a.workspace.interactive.dev.last_output_lines;
    assert!(
        out.contains(&"-pub fn scale_value(v: i32) -> i32 {".to_string()),
        "{out:?}"
    );
    assert!(
        out.contains(&"+pub fn scale_by_two(v: i32) -> i32 {".to_string()),
        "{out:?}"
    );
    assert!(
        !out.iter()
            .any(|l| l.starts_with("-//") || l.starts_with("+//"))
    );
    let mut status: Vec<_> = git(root, &["status", "--porcelain"])
        .lines()
        .map(str::to_owned)
        .collect();
    status.sort();
    // Cargo writes the lock file. Only the three renamed sources are modified.
    assert_eq!(
        status,
        [
            " M core/widget/src/lib.rs",
            " M core/widget/src/main.rs",
            " M core/widget/tests/it.rs",
            "?? Cargo.lock",
        ]
    );

    // 8. Bookmark a specific location for the next process.
    a.execute_mode_ui_action(ModeUiAction::DevToggleLog)
        .unwrap();
    goto_line(&mut a, 2);
    a.workspace.interactive.dev.move_col(8);
    assert_eq!(a.workspace.interactive.dev.cursor_col, 8);
    a.execute_mode_ui_action(ModeUiAction::DevBookmark).unwrap();
    assert!(a.mode_status.contains("Bookmarked"), "{}", a.mode_status);
    let dev = &a.workspace.interactive.dev;
    let snapshot = format!(
        "{:?}",
        (
            &dev.crates,
            &dev.files,
            dev.selected_crate_idx,
            dev.selected_file_idx,
            dev.cursor_line,
            dev.cursor_col,
            &dev.search_query,
            dev.editing,
            &dev.edit_lines,
        )
    );
    fs::write(
        root.parent().unwrap().parent().unwrap().join("dve04.state"),
        snapshot,
    )
    .unwrap();
}

fn reopen_phase(root: &Path) {
    let mut a = app();
    a.execute_mode_ui_action(ModeUiAction::DevReopen).unwrap();
    assert_eq!(a.mode_status, "Reopened saved source");
    let dev = &a.workspace.interactive.dev;
    let snapshot = format!(
        "{:?}",
        (
            &dev.crates,
            &dev.files,
            dev.selected_crate_idx,
            dev.selected_file_idx,
            dev.cursor_line,
            dev.cursor_col,
            &dev.search_query,
            dev.editing,
            &dev.edit_lines,
        )
    );
    let expected =
        fs::read_to_string(root.parent().unwrap().parent().unwrap().join("dve04.state")).unwrap();
    assert_eq!(snapshot, expected, "bookmark reopen lost state");
    assert!(!dev.dirty);
    assert_eq!(dev.edit_lines[2], "    let doubled = v * 2;");
}

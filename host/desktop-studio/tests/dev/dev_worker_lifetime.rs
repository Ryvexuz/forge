//! Real process lifecycle through the Studio UI, using only a bounded child
//! compiled from the fixed test source here. No workspace program is built.
use crate::scratch;
use foundation::path::Canonical as _;

use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::{ModeUiAction, resolve_forge_and_repo_roots},
    project_docs::dev_workspace,
    studio_shell::{DevWorkspaceState, StudioId},
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

const SOURCE: &str = "pub fn value() -> u8 { 1 }\n";
const PHASE: &str = "STUDIO_DEV_PROCESS_FIXTURE";
const CHILD: &str = r#"
use std::{env, fs, io::Write, path::Path, process, thread, time::{Duration, Instant}};
fn main() {
    let args = env::args().skip(1).collect::<Vec<_>>();
    assert_eq!(&args[..4], ["run","forge","--","cargo"]);
    assert!(matches!(args[4].as_str(), "check" | "test" | "clippy"));
    assert_eq!(&args[5..], ["--offline","-p","widget"]);
    let lease = fs::File::create("lease").unwrap();
    lease.try_lock().unwrap();
    fs::write("pid.tmp", process::id().to_string()).unwrap();
    fs::rename("pid.tmp","pid").unwrap();
    match fs::read_to_string("scenario").unwrap().as_str() {
        "hold" => {
            let start = Instant::now();
            while !Path::new("release").exists() && start.elapsed() < Duration::from_secs(12) {
                thread::sleep(Duration::from_millis(5));
            }
            fs::write("natural-exit", "released").unwrap();
        }
        "noisy" => {
            // Fill both pipes alternately before exit. Sequential drains deadlock.
            let mut out = std::io::stdout().lock();
            let mut err = std::io::stderr().lock();
            for i in 0..5000 {
                writeln!(out, "{i} {}", "x".repeat(40)).unwrap();
                writeln!(err, "{i} {}", "\t".repeat(320)).unwrap();
            }
            err.write_all(&vec![0xff; 3 * 1024 * 1024]).unwrap();
            writeln!(err, "\nlast error").unwrap();
        }
        "early" => {
            print!("first\r\nsecond");
            std::io::stdout().flush().unwrap();
            eprint!("third\n");
        }
        _ => panic!(),
    }
    process::exit(23);
}
"#;

fn install_child(dir: &Path) {
    static CHILD_BIN: OnceLock<Vec<u8>> = OnceLock::new();
    let bytes = CHILD_BIN.get_or_init(|| {
        fs::write(dir.join("owned.rs"), CHILD).unwrap();
        let target = dir.join(format!("owned{}", env::consts::EXE_SUFFIX));
        let status = Command::new("rustc")
            .current_dir(dir)
            .args(["--edition=2024", "owned.rs", "-o"])
            .arg(&target)
            .env("RUSTUP_AUTO_INSTALL", "0")
            .status()
            .unwrap();
        assert!(status.success());
        fs::read(target).unwrap()
    });
    let exe = DevWorkspaceState::broadsword_harness_path(dir);
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

struct Checkout(PathBuf);

impl Drop for Checkout {
    fn drop(&mut self) {
        // Release even the pre-fix child on a failed assertion.
        let _ = fs::write(self.0.join("release"), "");
        let start = Instant::now();
        while self.0.join("lease").exists()
            && !released(&self.0)
            && start.elapsed() < Duration::from_secs(2)
        {
            thread::sleep(Duration::from_millis(5));
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn isolated(name: &str, case: impl FnOnce(App, &Path)) {
    if let Some(dir) = env::var_os(PHASE) {
        let root = PathBuf::from(dir).join("projects/forge");
        assert_eq!(resolve_forge_and_repo_roots().unwrap().0, root);
        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::DevSelfHost);
        let dev = &mut app.workspace.interactive.dev;
        assert_eq!(dev.crates, ["core/widget"]);
        dev.select_file(1, &root);
        assert_eq!(dev.files[dev.selected_file_idx], "src/lib.rs");
        dev.last_command = "previous".into();
        dev.last_exit_code = Some(7);
        dev.last_output_lines = vec!["earlier diagnostics".into()];
        case(app, &root);
        return;
    }
    let checkout = Checkout(scratch::create_dir(env::temp_dir(), "dev-process"));
    let dir = checkout.0.canonical().unwrap();
    let root = dir.join("projects/forge");
    let src = root.join("core/widget/src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"core/widget\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    fs::write(
        src.parent().unwrap().join("Cargo.toml"),
        "[package]\nname = \"widget\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    for file in ["lib.rs", "main.rs"] {
        fs::write(src.join(file), SOURCE).unwrap();
    }
    install_child(&dir);
    let status = Command::new(env::current_exe().unwrap())
        .current_dir(&dir)
        .env(PHASE, &dir)
        .env("FORGE_SCRATCH_DIR", &dir)
        .args([
            "--exact",
            &crate::child_test::exact(module_path!(), name),
            "--nocapture",
        ])
        .status()
        .unwrap();
    assert!(status.success(), "isolated {name} failed");
}

fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "timeout waiting for {what}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn released(dir: &Path) -> bool {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join("lease"))
        .is_ok_and(|file| file.try_lock().is_ok())
}

fn assert_reaped() {
    assert!(released(Path::new(".")), "child still holds its lease");
    #[cfg(target_os = "linux")]
    {
        let pid = fs::read_to_string("pid").unwrap().parse::<u32>().unwrap();
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "unreaped child {pid}"
        );
    }
    assert!(
        !Path::new("natural-exit").exists(),
        "child ran to completion instead of being terminated"
    );
}

fn start(app: &mut App, scenario: &str) -> u64 {
    fs::write("scenario", scenario).unwrap();
    app.execute_mode_ui_action(ModeUiAction::DevRunCheck)
        .unwrap();
    app.bg_pool
        .snapshot()
        .into_iter()
        .find(|i| i.label.starts_with("dev cargo check"))
        .unwrap()
        .job_id
}

fn running(app: &mut App) -> u64 {
    let id = start(app, "hold");
    until("child lease", || Path::new("pid").exists());
    assert!(!released(Path::new(".")));
    id
}

fn finish(app: &mut App) {
    until("Studio to retire the job", || {
        app.step_and_render().unwrap();
        !app.dev_cargo_running()
    });
}

fn document(app: &App) -> String {
    dev_workspace::capture(app).unwrap().unwrap()
}

#[test]
fn early_exit_publishes_both_pipes_once() {
    isolated("early_exit_publishes_both_pipes_once", |mut app, _| {
        let id = start(&mut app, "early");
        finish(&mut app);
        assert_reaped();
        assert!(app.bg_pool.job_info(id).is_none());
        let dev = &app.workspace.interactive.dev;
        assert_eq!(dev.last_output_lines, ["first", "second", "third"]);
        assert_eq!(dev.last_exit_code, Some(23));
        assert_eq!(app.mode_status, "check exit 23");
        let expected = document(&app);
        app.step_and_render().unwrap();
        assert_eq!(document(&app), expected);
    });
}

#[test]
fn noisy_child_retains_bounded_saveable_tail_and_reports_loss() {
    isolated(
        "noisy_child_retains_bounded_saveable_tail_and_reports_loss",
        |mut app, _| {
            start(&mut app, "noisy");
            finish(&mut app);
            assert_reaped();
            let dev = &app.workspace.interactive.dev;
            let lines = &dev.last_output_lines;
            assert_eq!(dev.last_exit_code, Some(23));
            assert!(lines.len() <= 4096);
            assert_eq!(lines.last().unwrap(), "last error");
            assert!(lines.first().unwrap().contains("omitted"));
            assert!(
                lines.iter().any(|s| s.contains("truncated")),
                "missing overlong-line diagnostic"
            );
            assert!(lines.iter().any(|s| s.starts_with("4999 ")));
            assert_eq!(dev.output_scroll, lines.len().saturating_sub(8));
            dev_workspace::prepare(&document(&app)).unwrap();
        },
    );
}

#[test]
fn running_cancel_reaps_the_child_preserves_log_and_allows_retry() {
    isolated(
        "running_cancel_reaps_the_child_preserves_log_and_allows_retry",
        |mut app, _| {
            let previous = document(&app);
            let id = running(&mut app);
            assert!(app.bg_pool.request_cancel(id));
            finish(&mut app);
            assert_reaped();
            assert_eq!(document(&app), previous);
            assert!(app.mode_status.contains("check") && app.mode_status.contains("cancelled"));
            fs::remove_file("pid").unwrap();
            fs::write("scenario", "early").unwrap();
            app.execute_mode_ui_action(ModeUiAction::DevRunClippy)
                .unwrap();
            finish(&mut app);
            assert_eq!(app.mode_status, "clippy exit 23");
            assert_reaped();
        },
    );
}

#[test]
fn close_reaps_running_child_even_with_detached_pool_handle() {
    isolated(
        "close_reaps_running_child_even_with_detached_pool_handle",
        |mut app, _| {
            let id = running(&mut app);
            let handle = app.bg_pool.take_job(id).unwrap();
            drop(app);
            assert_reaped();
            assert!(!handle.wait().succeeded);
        },
    );
}

#[test]
fn failed_load_preserves_running_child_equal_reload_reaps_it() {
    isolated(
        "failed_load_preserves_running_child_equal_reload_reaps_it",
        |mut app, _| {
            let data = app.capture_project().unwrap();
            let expected = document(&app);
            let id = running(&mut app);
            let mut bad = app.capture_session();
            bad.set_studio_doc(dev_workspace::DOC_KEY, "{}".into())
                .unwrap();
            assert!(
                app.apply_session(&bad)
                    .unwrap_err()
                    .contains(dev_workspace::DOC_KEY)
            );
            assert!(app.dev_cargo_running());
            assert!(!released(Path::new(".")));
            app.apply_session(&data).unwrap();
            assert_reaped();
            assert!(!app.dev_cargo_running());
            assert!(app.bg_pool.job_info(id).is_none());
            app.step_and_render().unwrap();
            assert_eq!(document(&app), expected);
        },
    );
}

fn hold_workers(app: &mut App) -> Vec<mpsc::Sender<()>> {
    let mut blockers = vec![];
    for _ in 0..app.bg_pool.max_concurrent() {
        let (tx, rx) = mpsc::channel::<()>();
        blockers.push(tx);
        app.bg_pool
            .spawn_job("hold worker", move |_| {
                let _ = rx.recv_timeout(Duration::from_secs(10));
                Ok("released".into())
            })
            .unwrap();
    }
    blockers
}

#[test]
fn reload_drops_queued_command_before_spawn() {
    isolated("reload_drops_queued_command_before_spawn", |mut app, _| {
        let data = app.capture_project().unwrap();
        let blockers = hold_workers(&mut app);
        let id = start(&mut app, "early");
        assert_eq!(app.bg_pool.queued_count(), 1);
        app.apply_session(&data).unwrap();
        drop(blockers);
        let all = app.bg_pool.join_all();
        assert!(!Path::new("pid").exists(), "stale command launched");
        assert!(all.iter().all(|info| info.job_id != id));
        assert!(!app.dev_cargo_running());
    });
}

#[test]
fn dropping_pool_cancels_queue_without_publishing() {
    isolated(
        "dropping_pool_cancels_queue_without_publishing",
        |mut app, _| {
            let expected = document(&app);
            let blockers = hold_workers(&mut app);
            let id = start(&mut app, "early");
            let observer = app.bg_pool.observe(id).unwrap();
            assert_eq!(app.bg_pool.queued_count(), 1);
            drop(std::mem::take(&mut app.bg_pool));
            drop(blockers);
            assert!(observer.info().completed && !observer.info().succeeded);
            finish(&mut app);
            assert!(!Path::new("pid").exists());
            assert!(app.mode_status.contains("cancelled"));
            assert_eq!(document(&app), expected);
        },
    );
}

#[test]
fn queued_edit_and_undo_prevent_launch_without_polling() {
    isolated(
        "queued_edit_and_undo_prevent_launch_without_polling",
        |mut app, _| {
            let blockers = hold_workers(&mut app);
            let id = start(&mut app, "early");
            assert_eq!(app.bg_pool.queued_count(), 1);
            let dev = &mut app.workspace.interactive.dev;
            dev.insert_char('x');
            assert!(dev.undo_edit() && !dev.dirty);
            let expected = document(&app);
            drop(blockers);
            let all = app.bg_pool.join_all();
            assert!(
                !Path::new("pid").exists(),
                "obsolete queued input reached the child"
            );
            assert!(!all.iter().find(|info| info.job_id == id).unwrap().succeeded);
            finish(&mut app);
            assert_eq!(document(&app), expected);
        },
    );
}

#[test]
fn dropping_pool_reaps_running_child_before_any_frame() {
    isolated(
        "dropping_pool_reaps_running_child_before_any_frame",
        |mut app, _| {
            let expected = document(&app);
            let id = running(&mut app);
            let observer = app.bg_pool.observe(id).unwrap();
            drop(std::mem::take(&mut app.bg_pool));
            until("cancelled worker without a frame", || {
                observer.info().completed
            });
            assert!(!observer.info().succeeded);
            assert_reaped();
            finish(&mut app);
            assert_eq!(document(&app), expected);
        },
    );
}

#[test]
fn detached_cancellation_after_exit_prevents_late_adoption() {
    isolated(
        "detached_cancellation_after_exit_prevents_late_adoption",
        |mut app, _| {
            let expected = document(&app);
            let id = start(&mut app, "early");
            let observer = app.bg_pool.observe(id).unwrap();
            let handle = app.bg_pool.take_job(id).unwrap();
            until("successful worker before adoption", || {
                observer.info().completed
            });
            assert!(observer.info().succeeded);
            assert_reaped();
            handle.request_cancel();
            finish(&mut app);
            assert!(app.mode_status.contains("cancelled"));
            assert_eq!(document(&app), expected);
            assert!(handle.wait().succeeded);
        },
    );
}

#[test]
fn direct_test_uses_the_same_bounded_output() {
    isolated("direct_test_uses_the_same_bounded_output", |mut app, _| {
        fs::write("scenario", "noisy").unwrap();
        let dev = &mut app.workspace.interactive.dev;
        assert_eq!(
            dev.run_test_selected(&env::current_dir().unwrap()).unwrap(),
            23
        );
        assert_reaped();
        assert!(dev.last_command.contains("cargo test --offline -p widget"));
        assert!(
            dev.last_output_lines
                .iter()
                .any(|s| s.contains("truncated"))
        );
        assert_eq!(dev.last_output_lines.last().unwrap(), "last error");
        dev_workspace::prepare(&document(&app)).unwrap();
    });
}

#[test]
fn navigation_in_an_unchanged_draft_preserves_newer_status() {
    isolated(
        "navigation_in_an_unchanged_draft_preserves_newer_status",
        |mut app, _| {
            app.workspace.interactive.dev.insert_char('x');
            assert!(app.workspace.interactive.dev.dirty);
            start(&mut app, "early");
            app.workspace.interactive.dev.cursor_end();
            app.mode_status = "reading draft".into();
            finish(&mut app);
            assert_reaped();
            let dev = &app.workspace.interactive.dev;
            assert!(dev.dirty && dev.edit_lines[0].starts_with('x'));
            assert_eq!(dev.last_output_lines, ["first", "second", "third"]);
            assert_eq!(app.mode_status, "reading draft");
        },
    );
}

#[test]
fn switched_file_retires_running_child_before_publication() {
    isolated(
        "switched_file_retires_running_child_before_publication",
        |mut app, root| {
            running(&mut app);
            app.workspace.interactive.dev.select_file(2, root);
            app.mode_status = "inspecting main".into();
            let expected = document(&app);
            finish(&mut app);
            assert_reaped();
            assert_eq!(document(&app), expected);
            assert_eq!(app.mode_status, "inspecting main");
        },
    );
}

#[test]
fn switched_file_reaps_child_without_a_frame() {
    isolated(
        "switched_file_reaps_child_without_a_frame",
        |mut app, root| {
            let id = running(&mut app);
            let observer = app.bg_pool.observe(id).unwrap();
            app.workspace.interactive.dev.select_file(2, root);
            let expected = document(&app);
            until("worker cancellation before any frame", || {
                observer.info().completed
            });
            assert_reaped();
            assert!(!observer.info().succeeded);
            finish(&mut app);
            assert_eq!(document(&app), expected);
        },
    );
}

fn late_result(name: &str, change: impl FnOnce(&mut DevWorkspaceState, &Path)) {
    isolated(name, |mut app, root| {
        let id = start(&mut app, "early");
        until("finished worker before Studio polls", || {
            app.bg_pool.job_info(id).unwrap().completed
        });
        assert_reaped();
        change(&mut app.workspace.interactive.dev, root);
        app.mode_status = "current selection".into();
        let expected = document(&app);
        finish(&mut app);
        assert_eq!(app.mode_status, "current selection");
        assert_eq!(
            document(&app),
            expected,
            "obsolete result changed the current Dev document"
        );
        assert!(app.bg_pool.job_info(id).is_none());
    });
}

#[test]
fn switching_away_and_back_invalidates_unpolled_result() {
    late_result(
        "switching_away_and_back_invalidates_unpolled_result",
        |dev, root| {
            dev.select_file(2, root);
            dev.select_file(1, root);
            assert_eq!(dev.files[dev.selected_file_idx], "src/lib.rs");
        },
    );
}

#[test]
fn edit_then_undo_invalidates_unpolled_result() {
    late_result("edit_then_undo_invalidates_unpolled_result", |dev, _| {
        dev.insert_char('x');
        assert!(dev.undo_edit());
        assert!(!dev.dirty);
    });
}

#[test]
fn identical_save_invalidates_unpolled_result() {
    late_result("identical_save_invalidates_unpolled_result", |dev, root| {
        let saved = dev.save_current_file(root).unwrap();
        assert_eq!(fs::read_to_string(saved).unwrap(), SOURCE);
    });
}

#[test]
fn same_size_disk_change_invalidates_unpolled_result() {
    late_result(
        "same_size_disk_change_invalidates_unpolled_result",
        |_, root| {
            fs::write(
                root.join("core/widget/src/lib.rs"),
                SOURCE.replace('1', "2"),
            )
            .unwrap();
        },
    );
}

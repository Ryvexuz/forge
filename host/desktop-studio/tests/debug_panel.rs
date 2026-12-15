use desktop_studio::{
    DesktopStudioApp,
    debug_panel::{BREAK_RUN, CONTINUE, LEAVE, STEP, STOP},
    modes_ui::UiRect,
    studio_shell::StudioId,
    viewport::rgb,
    win32_host::HostEvent,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime},
};

const SOURCE: &str = r#"#[inline(never)]
fn weighted(a: i32, b: i32) -> i32 {
    let left = a * 3;
    let right = b + 8;
    let answer = left - right;
    std::hint::black_box(answer)
}

fn main() {
    std::fs::write(std::env::current_exe().unwrap().with_extension("started"), "ran").unwrap();
    let answer = weighted(17, 4);
    println!("weighted={answer}");
    std::process::exit(if answer == 39 { 0 } else { 1 });
}
"#;

fn fixture() -> (PathBuf, PathBuf, PathBuf) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = foundation::native::resolve_scratch_dir(None).join(format!(
        "studio debug {} {} {}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).unwrap();
    let dir = root.join("core/fixture");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("Cargo.toml"), "[package]\nname='case'\n").unwrap();
    let source = dir.join("src/main.rs");
    let exe = root.join(format!("weighted{}", std::env::consts::EXE_SUFFIX));
    fs::write(&source, SOURCE).unwrap();
    let result = Command::new("rustc")
        .current_dir(&root)
        .args(["--edition=2024", "-C", "debuginfo=2", "-C", "opt-level=0"])
        .arg(&source)
        .arg("-o")
        .arg(&exe)
        .env("RUSTUP_AUTO_INSTALL", "0")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    (root, source, exe)
}

fn point(app: &mut DesktopStudioApp, x: i32, y: i32) {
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

fn click(app: &mut DesktopStudioApp, button: UiRect) {
    point(app, button.x + button.w / 2, button.y + button.h / 2);
}

fn finish(app: &mut DesktopStudioApp) {
    let start = Instant::now();
    loop {
        app.step_and_render().unwrap();
        if !app.debug_view().unwrap().busy {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(25),
            "debug panel stuck"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn capture(app: &DesktopStudioApp, root: &Path, name: &str) {
    let fb = app.framebuffer();
    let rgba: Vec<u8> = fb
        .pixels()
        .iter()
        .flat_map(|p| {
            let [a, r, g, b] = p.to_be_bytes();
            [r, g, b, a]
        })
        .collect();
    let png = mediaio::export_rgba_png_bytes(fb.width() as u32, fb.height() as u32, &rgba).unwrap();
    fs::write(root.join(format!("{name}.png")), png).unwrap();
    for y in [113, 224, 442] {
        assert!((y..y + 14).any(|row| {
            fb.pixels()[row * fb.width() + 40..row * fb.width() + 1200]
                .iter()
                .any(|c| *c == rgb(234, 240, 246) || *c == rgb(108, 196, 255))
        }));
    }
}

#[test]
fn opt_in_debug_session_follows_the_real_cursor_and_restores_drafts() {
    let (root, source, exe) = fixture();
    let source_time = source.metadata().unwrap().modified().unwrap();
    let mut app = DesktopStudioApp::new();
    let dev = &mut app.workspace.interactive.dev;
    dev.scan_workspace(&root).unwrap();
    dev.select_file(1, &root);
    dev.insert_char('/');
    dev.select_file(0, &root);
    assert!(
        app.prepare_rust_debug(&exe, &source)
            .unwrap_err()
            .contains("draft")
    );
    let dev = &mut app.workspace.interactive.dev;
    dev.select_file(1, &root);
    assert!(dev.undo_edit());
    dev.save_current_file(&root).unwrap();
    // Restore the pristine timestamp after the no-content-change save for the local fixture.
    fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(source_time)
        .unwrap();
    dev.select_file(0, &root);
    dev.insert_char('#');
    let draft = dev.edit_lines.clone();
    app.prepare_rust_debug(&exe, &source).unwrap();
    finish(&mut app);
    assert_eq!(app.active_studio, StudioId::DevSelfHost);
    assert!(!app.workspace.interactive.dev.can_edit());
    assert!(app.run_script_text("debug_rust run").is_err());
    assert!(!exe.with_extension("started").try_exists().unwrap());
    capture(&app, &root, "ready");
    click(&mut app, BREAK_RUN);
    click(&mut app, STOP);
    finish(&mut app);
    assert!(app.debug_view().unwrap().status.starts_with("Stopped"));
    assert!(!exe.with_extension("started").try_exists().unwrap());
    point(&mut app, 140, 246 + 18 * 4 + 5);
    assert_eq!(app.workspace.interactive.dev.cursor_line, 4);
    click(&mut app, BREAK_RUN);
    assert!(app.debug_view().unwrap().busy);
    click(&mut app, BREAK_RUN);
    finish(&mut app);
    let view = app.debug_view().unwrap();
    assert_eq!(view.stopped_line, Some(5), "{}", view.status);
    assert_eq!(
        fs::read_to_string(exe.with_extension("started")).unwrap(),
        "ran"
    );
    for pair in [("left", "51"), ("right", "12")] {
        assert!(view.locals.contains(&(pair.0.into(), pair.1.into())));
    }
    assert_eq!(view.stops, 1);
    capture(&app, &root, "break");
    click(&mut app, STEP);
    finish(&mut app);
    let view = app.debug_view().unwrap();
    assert_eq!(view.stopped_line, Some(6), "{}", view.status);
    assert!(view.locals.contains(&("answer".into(), "39".into())));
    assert_eq!((view.stops, view.stacks, view.history.len()), (2, 1, 2));
    assert_eq!(app.workspace.interactive.dev.cursor_line, 5);
    capture(&app, &root, "step");
    click(&mut app, CONTINUE);
    finish(&mut app);
    let view = app.debug_view().unwrap();
    assert_eq!(view.exit_code, Some(0), "{}", view.status);
    assert_eq!(view.stops, 2);
    assert!(view.locals.is_empty());
    capture(&app, &root, "exit");
    click(&mut app, LEAVE);
    assert!(app.debug_view().is_none());
    let dev = &app.workspace.interactive.dev;
    assert!(dev.dirty && dev.can_edit());
    assert_eq!(dev.edit_lines, draft);
    assert_eq!(fs::read_to_string(&source).unwrap(), SOURCE);
    println!(
        "Studio pointer breakpoint=5 left=51 right=12 step=6 answer=39 stops=2 stacks=1 exit=0"
    );
}

#[test]
fn errors_recover_stop_and_reject_a_replaced_build() {
    let (root, source, exe) = fixture();
    let mut app = DesktopStudioApp::new();
    app.prepare_rust_debug(&exe, &source).unwrap();
    app.workspace.interactive.dev.dirty = true;
    click(&mut app, BREAK_RUN);
    assert!(app.debug_view().unwrap().status.contains("buffer changed"));
    app.workspace.interactive.dev.dirty = false;
    app.workspace.interactive.dev.edit_lines[0].push('!');
    click(&mut app, BREAK_RUN);
    assert!(app.debug_view().unwrap().status.contains("buffer changed"));
    app.workspace.interactive.dev.edit_lines[0].pop();
    point(&mut app, 140, 246 + 18 * 7 + 5);
    click(&mut app, BREAK_RUN);
    finish(&mut app);
    let view = app.debug_view().unwrap();
    assert!(view.status.contains("relocated"), "{}", view.status);
    capture(&app, &root, "error");
    point(&mut app, 140, 246 + 18 * 4 + 5);
    click(&mut app, BREAK_RUN);
    finish(&mut app);
    assert_eq!(app.debug_view().unwrap().stopped_line, Some(5));
    click(&mut app, STOP);
    finish(&mut app);
    let view = app.debug_view().unwrap();
    assert!(view.status.starts_with("Stopped"), "{}", view.status);
    assert!(view.stopped_line.is_none() && view.locals.is_empty());
    let timestamp = exe.metadata().unwrap().modified().unwrap();
    let mut bytes = fs::read(&exe).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&exe, bytes).unwrap();
    fs::File::options()
        .write(true)
        .open(&exe)
        .unwrap()
        .set_modified(timestamp)
        .unwrap();
    click(&mut app, BREAK_RUN);
    finish(&mut app);
    let view = app.debug_view().unwrap();
    assert!(view.status.contains("input changed"), "{}", view.status);
    app.select_studio(StudioId::Cad);
    app.step_and_render().unwrap();
    assert!(app.debug_view().is_none());
}

#[test]
fn command_line_requires_separate_explicit_debug_mode() {
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
            .args(args)
            .output()
            .unwrap()
    };
    let help = cli(&["--help"]);
    assert!(help.status.success());
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("--debug-rust")
    );
    for args in [
        &["--debug-rust"][..],
        &["--debug-rust", "--script", "fixture.rs"],
        &["--debug-rust", "prog", "source.rs", "--play"],
    ] {
        let result = cli(args);
        assert_eq!(result.status.code(), Some(1));
        assert!(
            String::from_utf8(result.stderr)
                .unwrap()
                .contains("Usage: broadsword-studio --debug-rust")
        );
    }
}

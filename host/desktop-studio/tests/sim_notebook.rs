use desktop_studio::{
    DesktopStudioApp as App, modes_ui::ModeUiAction, sim_notebook::Action, studio_shell::StudioId,
    viewport::rgb, win32_host::HostEvent as E,
};
use matrix_lang::TUTORIAL;
use std::{fs, path::Path, process::Command, time::SystemTime};

fn click(app: &mut App, x: i32, y: i32) {
    for event in [
        E::Click { x, y },
        E::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
        E::ViewportPointerUp,
    ] {
        assert!(app.handle_event(event).unwrap());
    }
}

fn capture(app: &mut App, dir: &Path, name: &str) {
    app.step_and_render().unwrap();
    let fb = app.framebuffer();
    let raw = fb
        .pixels()
        .iter()
        .flat_map(|p| {
            let [a, r, g, b] = p.to_be_bytes();
            [r, g, b, a]
        })
        .collect::<Vec<_>>();
    let image =
        mediaio::export_rgba_png_bytes(fb.width() as u32, fb.height() as u32, &raw).unwrap();
    fs::write(dir.join(format!("{name}.png")), image).unwrap();
}

fn cleared(app: &mut App, dir: &Path, name: &str) {
    assert!(
        app.notebook_output().is_none(),
        "stale notebook after {name}"
    );
    capture(app, dir, name);
    for top in [176, 412] {
        for y in top..top + 180 {
            let offset = y * 1280 + 824;
            assert!(
                app.framebuffer().pixels()[offset..offset + 400]
                    .iter()
                    .all(|&c| c != rgb(56, 189, 248))
            );
        }
        assert_eq!(
            app.framebuffer().pixels()[(top + 42) * 1280 + 997],
            rgb(24, 34, 49)
        );
    }
}

fn spectrum(app: &mut App, dir: &Path, name: &str, wide: bool) {
    capture(app, dir, name);
    let doc = app.notebook_output().expect("successful run");
    let input = &doc.value("mag_in").unwrap().data;
    let filtered = &doc.value("mag_out").unwrap().data;
    assert_eq!((input.len(), filtered.len()), (513, 513));
    assert!((input[50] - 1.).abs() < 1e-9 && (input[220] - 0.8).abs() < 1e-9);
    assert!((filtered[50] - 1.).abs() < 0.01);
    if wide {
        assert!((0.78..0.81).contains(&filtered[220]));
    } else {
        assert!((20. * (filtered[220] / 0.8).log10() + 63.2376467638).abs() < 1e-8);
    }
    for (top, cell, range) in [
        (176, "source", 41..=43),
        (412, "filter", if wide { 42..=45 } else { 168..=170 }),
    ] {
        let pixels = app.framebuffer().pixels();
        let peak = |x: usize| {
            (0..180)
                .find(|y| ((pixels[(top + y) * 1280 + 824 + x] >> 8) & 255) > 70)
                .unwrap()
        };
        // 10 + 380 * frequency / 512 and y = 170 - 160 * relative amplitude.
        assert!((9..=11).contains(&peak(47)));
        assert!(range.contains(&peak(173)), "{name} {cell} {}", peak(173));
        let plot = doc.plot(cell).unwrap();
        for (j, p) in plot.rgba.as_chunks::<4>().0.iter().enumerate() {
            assert_eq!(
                pixels[(top + j / 400) * 1280 + 824 + j % 400],
                rgb(p[0], p[1], p[2])
            );
        }
    }
    let mut csv = String::new();
    for var in ["fs", "t", "sig", "mag_in", "h", "clean", "mag_out"] {
        let value = doc.value(var).unwrap();
        csv.push_str(var);
        for x in &value.data {
            csv.push_str(&format!(",{x:.17e}"));
        }
        csv.push('\n');
    }
    fs::write(dir.join(format!("{name}.csv")), csv).unwrap();
    println!(
        "pid={} {name} 220Hz input={} output={}",
        std::process::id(),
        input[220],
        filtered[220]
    );
}

#[test]
fn tutorial_edit_invalidation_history_and_fresh_process() {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    let scratch = foundation::native::resolve_scratch_dir(None);
    let expected = TUTORIAL.replace("\r\n", "\n").replace("65, 110", "65, 245");
    if let Ok(id) = std::env::var("STUDIO_NOTEBOOK_TEST_CHILD") {
        let dir = scratch.join(format!("sim-{}", id.parse::<u128>().unwrap()));
        let saved = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                p.extension().is_some_and(|s| s == "book")
                    && p.file_stem().unwrap().to_string_lossy().starts_with("sim-")
            })
            .unwrap();
        assert_eq!(fs::read_to_string(&saved).unwrap(), expected);
        app.open_notebook(&saved).unwrap();
        spectrum(&mut app, &dir, "fresh", true);
        return;
    }
    let id = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = scratch.join(format!("sim-{id}"));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tutorial.book");
    fs::write(&path, TUTORIAL).unwrap();
    app.open_notebook(&path).unwrap();
    click(&mut app, 997, 516);
    assert!(app.mode_status.starts_with("mag_out[220] = 5.510711"));
    spectrum(&mut app, &dir, "opened", false);
    assert!(app.run_active_preset().is_err());
    assert!(
        app.execute_mode_ui_action(ModeUiAction::SimSolveAndPublish)
            .is_err()
    );
    assert!(
        app.execute_mode_ui_action(ModeUiAction::AudioTogglePlay)
            .is_err()
    );
    click(&mut app, 888, 690);
    click(
        &mut app,
        94 + 8 * "h = fir_lowpass(65, 110".len() as i32,
        432,
    );
    app.handle_event(E::TextChar('x')).unwrap();
    cleared(&mut app, &dir, "draft");
    click(&mut app, 997, 516);
    assert!(app.mode_status.contains("Run All first"));
    click(&mut app, 955, 92);
    assert!(app.mode_status.contains("filter:"), "{}", app.mode_status);
    cleared(&mut app, &dir, "failed");
    app.handle_event(E::DevSaveFile).unwrap();
    assert!(app.mode_status.contains("Run All"));
    assert!(app.open_notebook(&path).is_err());
    assert_eq!(
        fs::read_dir(&dir)
            .unwrap()
            .filter(|e| e
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|s| s == "book"))
            .count(),
        1
    );
    app.handle_event(E::Undo).unwrap();
    spectrum(&mut app, &dir, "undo", false);
    app.handle_event(E::Redo).unwrap();
    cleared(&mut app, &dir, "redo");
    click(&mut app, 706, 91);
    for _ in 0..3 {
        app.handle_event(E::TextBackspace).unwrap();
    }
    for ch in "245".chars() {
        app.handle_event(E::TextChar(ch)).unwrap();
    }
    assert!(
        app.execute_mode_ui_action(ModeUiAction::Notebook(Action::Redo))
            .is_err()
    );
    click(&mut app, 955, 92);
    click(&mut app, 997, 516);
    assert!(app.mode_status.starts_with("mag_out[220] = 7.928337"));
    spectrum(&mut app, &dir, "edited", true);
    app.handle_event(E::TextEscape).unwrap();
    assert!(app.mode_status.contains("unsaved"));
    app.handle_event(E::SelectStudio(StudioId::Audio)).unwrap();
    for action in [
        Action::Run,
        Action::Fem,
        Action::Undo,
        Action::SaveCopy,
        Action::Reopen,
    ] {
        assert!(
            app.execute_mode_ui_action(ModeUiAction::Notebook(action))
                .is_err()
        );
    }
    app.handle_event(E::SelectStudio(StudioId::SimAnalysis))
        .unwrap();
    fs::write(&path, TUTORIAL.replace("110", "125")).unwrap();
    click(&mut app, 1077, 92);
    assert!(app.mode_status.contains("changed on disk"));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        TUTORIAL.replace("110", "125")
    );
    fs::write(&path, TUTORIAL).unwrap();
    app.handle_event(E::DevSaveFile).unwrap();
    let copy = Path::new(app.mode_status.strip_prefix("Saved ").unwrap());
    assert_eq!(copy.parent(), Some(dir.as_path()));
    assert_ne!(copy, path);
    assert_eq!(fs::read_to_string(copy).unwrap(), expected);
    assert_eq!(fs::read_to_string(&path).unwrap(), TUTORIAL);
    click(&mut app, 1194, 92);
    assert!(app.notebook_output().is_none());
    click(&mut app, 170, 205);
    spectrum(&mut app, &dir, "reopened", true);
    let process = Command::new(std::env::current_exe().unwrap())
        .args(["--test-threads=1", "--nocapture"])
        .env("STUDIO_NOTEBOOK_TEST_CHILD", id.to_string())
        .output()
        .unwrap();
    println!(
        "Child process status {}\n{}\n{}",
        process.status,
        String::from_utf8_lossy(&process.stdout),
        String::from_utf8_lossy(&process.stderr)
    );
    assert!(process.status.success());
    for suffix in ["csv", "png"] {
        assert!(
            fs::read(dir.join(format!("fresh.{suffix}"))).unwrap()
                == fs::read(dir.join(format!("reopened.{suffix}"))).unwrap(),
            "fresh {suffix}"
        );
    }
}

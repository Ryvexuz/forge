use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App, modes_ui::ModeUiAction, sim_notebook::Action, studio_shell::StudioId,
    viewport::rgb, win32_host::HostEvent as E,
};
use matrix_lang::TUTORIAL;
use std::{fs, path::Path, process::Command};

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
    let expected = TUTORIAL.replace("\r\n", "\n").replace("65, 110", "65, 245");
    if let Some(dir) = std::env::var_os("STUDIO_NOTEBOOK_TEST_CHILD") {
        let dir = std::path::PathBuf::from(dir);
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
    let dir = scratch::create_dir(foundation::native::resolve_scratch_dir(None), "sim");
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
        .args([
            "--exact",
            &crate::child_test::exact(
                module_path!(),
                "tutorial_edit_invalidation_history_and_fresh_process",
            ),
            "--test-threads=1",
            "--nocapture",
        ])
        .env("STUDIO_NOTEBOOK_TEST_CHILD", &dir)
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

#[test]
fn matrix_literals_run_in_sim_and_publish_csv_svg_to_asset_db() {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    let mut db = asset_db::AssetDb::new();
    assert!(app.publish_notebook_output(&mut db).is_err());
    assert_eq!(db.asset_count(), 0);

    let dir = scratch::create_dir(foundation::native::resolve_scratch_dir(None), "simdb");
    let path = dir.join("spectra.book");
    // `;` inside a literal is a row separator, not a second Sim statement.
    fs::write(
        &path,
        "schema=matrix-notebook-v1\n\
         %% data plot=y\n\
         A = [1 2; 3 4]; x = A(:, 2)'\n\
         y = [x 5 6] .^ 2\n\
         %% spectrum plot=m\n\
         s = fft(y)\n\
         m = abs(s(1, :))\n",
    )
    .unwrap();
    app.open_notebook(&path).unwrap();
    let doc = app.notebook_output().expect("notebook ran");
    assert_eq!(doc.value("y").unwrap().data, [4., 16., 25., 36.]);
    // DFT of [4 16 25 36]: X0 = 81, X2 = 4 - 16 + 25 - 36 = -23.
    assert!((doc.value("m").unwrap().data[0] - 81.).abs() < 1e-10);
    assert!((doc.value("m").unwrap().data[2] - 23.).abs() < 1e-10);

    let published = app.publish_notebook_output(&mut db).unwrap();
    assert_eq!(published.csv_uri, "notebook://spectra/values.csv");
    assert_eq!(
        published.svg_uris,
        [
            "notebook://spectra/data.svg",
            "notebook://spectra/spectrum.svg"
        ]
    );
    // Persist and reload the store, then read everything back from disk.
    let store = dir.join("assets");
    db.save_to_dir(&store).unwrap();
    let loaded = asset_db::AssetDb::load_from_dir(&store).unwrap();
    assert_eq!(loaded.asset_count(), 3);

    let csv_rec = loaded.get_by_uri(&published.csv_uri).unwrap();
    assert_eq!(csv_rec.kind, asset_db::AssetKind::Generic);
    assert_eq!(csv_rec.metadata["format"], "csv");
    assert_eq!(csv_rec.metadata["variables"], "5");
    let csv = std::str::from_utf8(&csv_rec.payload).unwrap();
    let mut lines = csv.lines();
    assert_eq!(lines.next(), Some("variable,row,col,value"));
    let mut rows = 0;
    for line in lines {
        let f: Vec<&str> = line.split(',').collect();
        let value = doc.value(f[0]).unwrap();
        let (r, c): (usize, usize) = (f[1].parse().unwrap(), f[2].parse().unwrap());
        let v: f64 = f[3].parse().unwrap();
        assert_eq!(v, value.data[(r - 1) * value.cols + c - 1], "{line}");
        rows += 1;
    }
    assert_eq!(rows, 4 + 2 + 4 + 8 + 4);
    assert!(csv.contains("\nA,2,1,3\n") && csv.contains("\ny,1,4,36\n"));

    for (uri, cell) in published.svg_uris.iter().zip(["data", "spectrum"]) {
        let rec = loaded.get_by_uri(uri).unwrap();
        assert_eq!(rec.metadata["format"], "svg");
        assert_eq!(rec.metadata["cell"], cell);
        let svg = std::str::from_utf8(&rec.payload).unwrap();
        assert_eq!(svg, doc.plot(cell).unwrap().svg);
        assert!(svg.starts_with("<svg") && svg.contains("<polyline"));
    }

    // Republishing identical outputs does not bump versions.
    let before = db.get_by_uri(&published.csv_uri).unwrap().version;
    app.publish_notebook_output(&mut db).unwrap();
    assert_eq!(db.get_by_uri(&published.csv_uri).unwrap().version, before);
    // An edit invalidates the outputs, so nothing new can be published.
    click(&mut app, 888, 690);
    app.handle_event(E::TextChar('x')).unwrap();
    assert!(app.notebook_output().is_none());
    assert!(app.publish_notebook_output(&mut db).is_err());
}

/// The plot slot's pixels must be the cell's rendered plot.
fn shows_plot(app: &App, cell: &str, slot: usize) {
    let plot = app.notebook_output().unwrap().plot(cell).unwrap();
    let top = 176 + slot * 236;
    for (j, p) in plot.rgba.as_chunks::<4>().0.iter().enumerate() {
        assert_eq!(
            app.framebuffer().pixels()[(top + j / 400) * 1280 + 824 + j % 400],
            rgb(p[0], p[1], p[2]),
            "{cell} pixel {j}"
        );
    }
}

#[test]
fn matlab_spectral_tutorial_opens_edits_saves_and_publishes() {
    let book = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../domains/sim/matrix-lang/examples/basic_spectral_analysis.book"),
    )
    .unwrap()
    .replace("\r\n", "\n");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    let dir = scratch::create_dir(foundation::native::resolve_scratch_dir(None), "spectral");
    let path = dir.join("spectral.book");
    fs::write(&path, &book).unwrap();
    app.open_notebook(&path).unwrap();
    assert_eq!(app.mode_status, "All cells ran");
    capture(&mut app, &dir, "signal-page");

    app.execute_mode_ui_action(ModeUiAction::Notebook(Action::Next))
        .unwrap();
    capture(&mut app, &dir, "figure-page");
    shows_plot(&app, "spectrum", 0);
    shows_plot(&app, "centered", 1);
    // 15 Hz one-sided, and -40 Hz on the centred axis.
    click(&mut app, 921, 250);
    assert!(
        app.mode_status.starts_with("sample 150: x = 15, "),
        "{}",
        app.mode_status
    );
    click(&mut app, 904, 486);
    assert!(
        app.mode_status.starts_with("sample 100: x = -40, "),
        "{}",
        app.mode_status
    );

    let mut db = asset_db::AssetDb::new();
    let published = app.publish_notebook_output(&mut db).unwrap();
    assert_eq!(
        published.svg_uris,
        [
            "notebook://spectral/centered.svg",
            "notebook://spectral/spectrum.svg"
        ]
    );
    for (uri, cell) in published.svg_uris.iter().zip(["centered", "spectrum"]) {
        let svg = &db.get_by_uri(uri).unwrap().payload;
        let doc = app.notebook_output().unwrap();
        assert_eq!(svg.as_slice(), doc.plot(cell).unwrap().svg.as_bytes());
    }
    let values = db.get_by_uri(&published.csv_uri).unwrap();
    assert_eq!(values.metadata["variables"], "10");
    let csv = std::str::from_utf8(&values.payload).unwrap();
    assert!(csv.contains("\ny.re,1,1000,") && csv.contains("\ny0.im,1,1000,"));

    // Type at the end of the first figure's ylabel string.
    click(&mut app, 94 + 8 * "ylabel('Power".len() as i32, 278);
    app.handle_event(E::TextChar('!')).unwrap();
    assert!(app.notebook_output().is_none());
    app.handle_event(E::RunPreset).unwrap();
    assert_eq!(app.mode_status, "All cells ran");
    let label = |app: &App| {
        app.notebook_output()
            .unwrap()
            .figure("spectrum")
            .unwrap()
            .y_label
            .clone()
    };
    assert_eq!(label(&app), "Power!");

    app.handle_event(E::DevSaveFile).unwrap();
    let copy = app.mode_status.strip_prefix("Saved ").unwrap().to_owned();
    let expected = book.replacen("ylabel('Power')", "ylabel('Power!')", 1);
    assert_eq!(fs::read_to_string(&copy).unwrap(), expected);
    let before = app.notebook_output().unwrap().outputs_csv().unwrap();
    app.open_notebook(Path::new(&copy)).unwrap();
    assert_eq!(
        app.notebook_output().unwrap().outputs_csv().unwrap(),
        before
    );
    assert_eq!(label(&app), "Power!");

    // A complex result and a cell that assigns nothing both have a panel.
    let small = dir.join("small.book");
    fs::write(
        &small,
        "schema=matrix-notebook-v2\n%% spectrum\ny = fft([1 2 3])\n%% reset\nrng('default')\n",
    )
    .unwrap();
    app.open_notebook(&small).unwrap();
    capture(&mut app, &dir, "complex-page");
    // Commands do not count against "assign each variable once".
    let twice = dir.join("twice.book");
    fs::write(
        &twice,
        "schema=matrix-notebook-v2\n%% a\nrng('default'); rng('default')\ny = 1\ny = 2\n",
    )
    .unwrap();
    assert!(app.open_notebook(&twice).unwrap_err().contains("only once"));
    println!("spectral captures in {}", dir.display());
}

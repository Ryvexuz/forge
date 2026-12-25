//! Failed actions and bad input in the Studio window become status text.
//! Scripts still fail, and a fatal frame leaves a recovery copy behind.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    geo_real_import::GeoImportConfig,
    modes_ui::{GEO_IMPORT_REAL_BTN, IMG_CANVAS_RECT, UiRect},
    run_studio_script_file,
    session::{StudioSessionData, recovery::Recovery},
    studio_shell::StudioId,
    win32_host::HostEvent,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use window_input::latency::FakeClock;
use window_input::pen::{PenPhase, PenSample, PenTimeSource};

const CHILD_DIR: &str = "STUDIO_UI_ERROR_TEST_DIR";

fn folder(name: &str) -> PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), name)
}

/// Unsaved paint, a hidden model and an unassigned graph draft.
fn app_with_drafts() -> App {
    let mut app = App::new_cpu_preview();
    app.run_script_text("model_new\nmodel_set floors 2\nmodel_hide")
        .unwrap();
    app.select_studio(StudioId::ImageTexture);
    let canvas = IMG_CANVAS_RECT;
    app.handle_event(pointer_down(canvas)).unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    app.run_script_text("graph_new\ngraph_add image.solid 0 0 0.4")
        .unwrap();
    assert!(app.workspace.interactive.paint.stroke_count > 0);
    app
}

#[derive(Debug, PartialEq)]
struct Drafts {
    unsaved: Vec<&'static str>,
    pixels: Vec<[u8; 4]>,
    graph: String,
    model: Option<(bool, String)>,
}

fn drafts(app: &mut App) -> Drafts {
    let graph = app.run_script_text("query graph").unwrap().queries[0]
        .1
        .clone();
    // A recovery snapshot reads the project without marking it saved.
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let mut snapshot =
        Recovery::new(&scratch::create_dir(dir, "ui-error-drafts").join("a.bssession"));
    snapshot.checkpoint(app).unwrap();
    let model = saved_model(snapshot.path().unwrap());
    assert!(model.is_some());
    Drafts {
        unsaved: app.unsaved_documents(),
        pixels: app.workspace.interactive.paint.pixels.clone(),
        graph,
        model,
    }
}

fn pointer_down(rect: UiRect) -> HostEvent {
    HostEvent::ViewportPointerDown {
        x: rect.x + rect.w / 2,
        y: rect.y + rect.h / 2,
        right_button: false,
        shift: false,
    }
}

/// `ev` fails for callers, but the window reports it, keeps every draft and
/// still draws the next frame.
#[track_caller]
fn assert_contained(app: &mut App, ev: HostEvent, prefix: &str) {
    let before = drafts(app);
    assert_reported(app, ev, prefix);
    assert_eq!(drafts(app), before);
    app.step_and_render().unwrap();
}

#[track_caller]
fn assert_reported(app: &mut App, ev: HostEvent, prefix: &str) {
    let error = app
        .handle_event(ev)
        .expect_err("the event must really fail");
    app.mode_status.clear();
    let (keep_running, painted) = app.handle_window_event(ev, &FakeClock::new(1_000));
    assert!(keep_running, "{ev:?} closed the window");
    assert!(painted.is_none());
    assert_eq!(app.mode_status, format!("{prefix}: {error}"));
}

/// Rerun one test in a child process whose working folder is a Forge
/// checkout with a damaged DEM, and whose scratch and temp folders sit below
/// a regular file, so nothing can be written there.
fn run_child(test: &str) {
    let dir = folder("ui-error-child");
    for part in ["core", "platform", "host", "domains/geo/gis-core/test_data"] {
        fs::create_dir_all(dir.join(part)).unwrap();
    }
    fs::write(dir.join("Cargo.toml"), "").unwrap();
    fs::write(
        dir.join("domains/geo/gis-core/test_data/mt_rainier_patch_utm10n.tif"),
        "not a GeoTIFF",
    )
    .unwrap();
    let file = dir.join("regular-file");
    fs::write(&file, "").unwrap();
    let blocked = file.join("below");
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            &crate::child_test::exact(module_path!(), test),
            "--nocapture",
        ])
        .current_dir(&dir)
        .env(CHILD_DIR, &dir)
        .env("FORGE_SCRATCH_DIR", &blocked);
    for var in ["TMPDIR", "TMP", "TEMP"] {
        child.env(var, &blocked);
    }
    let output = child.output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_failed_dem_import_button_is_status_text() {
    if std::env::var_os(CHILD_DIR).is_none() {
        return run_child("a_failed_dem_import_button_is_status_text");
    }
    let mut app = app_with_drafts();
    app.select_studio(StudioId::Geo);
    assert_contained(&mut app, pointer_down(GEO_IMPORT_REAL_BTN), "Action failed");
}

#[test]
fn a_missing_dem_path_fails_for_callers_and_keeps_drafts() {
    let mut app = app_with_drafts();
    app.select_studio(StudioId::Geo);
    let before = drafts(&mut app);
    let missing = GeoImportConfig::new(folder("missing-dem").join("absent.tif"), Vec::new());
    assert!(app.import_real_geo_and_export_map(&missing).is_err());
    assert_eq!(drafts(&mut app), before);
    app.step_and_render().unwrap();
}

#[test]
fn a_failed_preset_is_status_text() {
    let mut app = app_with_drafts();
    app.select_studio(StudioId::Cad);
    // Recovery validates the whole project, so capture the drafts before
    // injecting a radius that cannot be saved or used to build a solid.
    let before = drafts(&mut app);
    let original = app.workspace.interactive.cad.fillet_r_m;
    let mut recovery = Recovery::new(&folder("bad-preset").join("scene.bssession"));
    recovery.checkpoint(&app).unwrap();
    let copy = recovery.path().unwrap().to_owned();
    let bytes = fs::read(&copy).unwrap();
    app.workspace.interactive.cad.fillet_r_m = 1.0;
    assert_reported(&mut app, HostEvent::RunPreset, "Preset failed");
    assert_eq!(app.workspace.interactive.cad.fillet_r_m, 1.0);
    let error = recovery.checkpoint(&app).unwrap_err();
    assert!(error.contains("CAD fillet_r_m"), "{error}");
    assert_eq!(recovery.path(), Some(copy.as_path()));
    assert_eq!(fs::read(&copy).unwrap(), bytes);
    app.step_and_render().unwrap();
    assert_eq!(app.workspace.interactive.cad.fillet_r_m, 1.0);
    app.workspace.interactive.cad.fillet_r_m = original;
    assert_eq!(drafts(&mut app), before);
}

#[test]
fn an_unwritable_save_is_status_text() {
    if std::env::var_os(CHILD_DIR).is_none() {
        return run_child("an_unwritable_save_is_status_text");
    }
    let mut app = app_with_drafts();
    app.select_studio(StudioId::Dcc);
    assert_contained(&mut app, HostEvent::SaveLevel, "Save failed");
    assert_contained(&mut app, HostEvent::PackagePortableGame, "Export failed");
}

fn pen(phase: PenPhase, x: i32, y: i32, t0_us: u64) -> PenSample {
    PenSample {
        id: 7,
        phase,
        x,
        y,
        pressure: 0.5,
        tilt_x: 0,
        tilt_y: 0,
        rotation: 0,
        t0_us,
        source: PenTimeSource::Synthetic,
    }
}

#[test]
fn invalid_pen_samples_are_status_text_and_end_the_stroke() {
    let clock = FakeClock::new(1_000);
    let mut app = app_with_drafts();
    app.run_script_text("graph_abort").unwrap();
    let (x, y) = (IMG_CANVAS_RECT.x + 8, IMG_CANVAS_RECT.y + 8);
    let good = pen(PenPhase::Move, x + 8, y + 8, 200);
    let bad = [
        PenSample {
            pressure: f32::NAN,
            ..good
        },
        PenSample {
            pressure: f32::INFINITY,
            ..good
        },
        PenSample {
            pressure: -0.1,
            ..good
        },
        PenSample {
            pressure: 1.5,
            ..good
        },
        PenSample { tilt_x: 91, ..good },
        PenSample {
            tilt_y: i16::MIN,
            ..good
        },
        PenSample {
            rotation: 360,
            ..good
        },
        PenSample { t0_us: 1, ..good },
    ];
    for sample in bad {
        let (_, dab) =
            app.handle_window_event(HostEvent::Pen(pen(PenPhase::Down, x, y, 100)), &clock);
        assert!(dab.is_some(), "the stroke starts");
        let pixels = app.workspace.interactive.paint.pixels.clone();
        app.mode_status.clear();
        let handled = app.handle_window_event(HostEvent::Pen(sample), &clock);
        assert_eq!(handled, (true, None), "{sample:?}");
        assert!(
            app.mode_status.starts_with("Pen input failed: "),
            "{sample:?}: {}",
            app.mode_status
        );
        assert!(!app.pen_active);
        assert_eq!(app.pen_pressure, 1.0);
        // The rest of the dropped gesture paints nothing.
        app.handle_window_event(HostEvent::Pen(good), &clock);
        assert_eq!(app.workspace.interactive.paint.pixels, pixels);
        app.step_and_render().unwrap();
    }
    // Off-window positions are ordinary motion, never an overflow.
    for edge in [i32::MIN, i32::MAX] {
        for phase in [PenPhase::Down, PenPhase::Move, PenPhase::Up] {
            let (keep, dab) =
                app.handle_window_event(HostEvent::Pen(pen(phase, edge, edge, 300)), &clock);
            assert!(keep && dab.is_none());
        }
    }
    app.handle_window_event(
        HostEvent::PenPressure {
            pressure: f32::NAN,
            tilt_x: 0,
            tilt_y: 0,
            is_pen: true,
        },
        &clock,
    );
    assert_eq!(app.pen_pressure, 1.0);
}

#[test]
fn close_still_closes_a_clean_window_and_asks_about_drafts() {
    let clock = FakeClock::new(1_000);
    let mut clean = App::new_cpu_preview();
    clean
        .save_session_to_path(&folder("ui-error-close").join("a.bssession"))
        .unwrap();
    let mut dirty = app_with_drafts();
    assert_eq!(
        dirty.handle_window_event(HostEvent::Close, &clock),
        (true, None)
    );
    let fallible = App::new_cpu_preview()
        .handle_event(HostEvent::Close)
        .unwrap();
    assert_eq!(
        clean.handle_window_event(HostEvent::Close, &clock).0,
        fallible
    );
}

#[test]
fn scripts_still_return_errors() {
    let dir = folder("ui-error-script");
    for line in ["no_such_verb", "project_open absent.bssession"] {
        let error = App::new_cpu_preview().run_script_text(line).unwrap_err();
        assert!(!error.is_empty());
        let file = dir.join("fail.bs");
        fs::write(&file, line).unwrap();
        assert!(run_studio_script_file(&file).is_err(), "{line}");
    }
}

/// The `model=<visible> <bytes>` record of a project file: its visibility
/// flag and scene.
fn model_record(text: &str) -> Option<(bool, String)> {
    let (_, record) = text.split_once("\nmodel=")?;
    let (head, body) = record.split_once('\n')?;
    let (visible, len) = head.split_once(' ')?;
    Some((visible == "1", body[..len.parse().ok()?].to_owned()))
}

fn saved_model(file: &Path) -> Option<(bool, String)> {
    let text = fs::read_to_string(file).unwrap();
    StudioSessionData::from_text(&text).unwrap();
    model_record(&text)
}

#[test]
fn a_fatal_frame_writes_a_recovery_copy_first() {
    let project = folder("ui-error-fatal").join("scene.bssession");
    let mut app = App::with_corrupt(true);
    app.run_script_text("model_new\nmodel_set floors 2")
        .unwrap();
    app.save_session_to_path(&project).unwrap();
    let saved = fs::read(&project).unwrap();
    app.run_script_text("model_set floors 3\nmodel_hide")
        .unwrap();
    let error = app.step_and_render().unwrap_err();

    let mut recovery = Recovery::new(&project);
    let fatal = app.recover_before_fatal(Some(&mut recovery), error.clone());
    let copy = recovery.path().expect("a recovery copy").to_owned();
    assert!(fatal.starts_with(&error), "{fatal}");
    assert!(fatal.contains(&copy.display().to_string()), "{fatal}");
    let unsaved = saved_model(&copy).expect("the model is in the copy");
    assert_ne!(Some(&unsaved), saved_model(&project).as_ref());
    let mut reopened = App::new_cpu_preview();
    reopened.load_session_from_path(&copy).unwrap();
    assert_eq!(
        model_record(&reopened.capture_project().unwrap().to_text()),
        Some(unsaved.clone())
    );
    assert_eq!(
        fs::read(&project).unwrap(),
        saved,
        "the project is untouched"
    );

    // A project folder that cannot be written falls back to scratch.
    let mut blocked = Recovery::new(&project.join("below.bssession"));
    let fatal = app.recover_before_fatal(Some(&mut blocked), error.clone());
    assert!(blocked.path().is_none());
    let copy = fatal
        .split('"')
        .nth(1)
        .map(PathBuf::from)
        .expect("a quoted fallback path");
    assert!(copy.starts_with(foundation::native::resolve_scratch_dir(None)));
    assert_eq!(saved_model(&copy), Some(unsaved));
    fs::remove_file(copy).unwrap();
}

#[test]
fn a_failed_recovery_never_hides_the_fatal_error() {
    if std::env::var_os(CHILD_DIR).is_none() {
        return run_child("a_failed_recovery_never_hides_the_fatal_error");
    }
    let fatal = app_with_drafts().recover_before_fatal(None, "device lost".into());
    assert!(
        fatal.starts_with("device lost. Recovery also failed: "),
        "{fatal}"
    );
}

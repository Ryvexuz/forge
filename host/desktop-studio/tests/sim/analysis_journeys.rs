//! Distinguish the editable Sim documents, fixed suite inputs and the
//! standalone control study by reading the data each actually publishes.

use crate::scratch;

use asset_db::AssetDb;
use block_sim::motor::Scope as Channel;
use desktop_studio::{
    DesktopStudioApp as App,
    control_sim_bridge::{
        ComplianceSpec, ControlMode, ControlSimBridgeSpec, FrequencyGridSpec, TransferFunctionSpec,
        run_control_sim_bridge,
    },
    modes_ui::ModeUiAction as Action,
    motor_panel::MotorAction,
    sim_notebook::Action as Book,
    sim_suite_panel::{
        SIM_CFD_FRAME_URI, SIM_SUITE_JSON_URI, SIM_SUITE_REPORT_URI, SIM_THERMAL_FRAME_URI,
        SimSuiteAction as Suite,
    },
    studio_shell::StudioId,
    win32_host::HostEvent as Event,
};
use sim_studio::FaultTarget;
use std::{fs, path::PathBuf};

struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        Self(scratch::create_dir(
            std::env::temp_dir(),
            "analysis-journey",
        ))
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sim() -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    app
}

fn motor(app: &mut App, action: MotorAction) {
    app.execute_mode_ui_action(Action::Motor(action)).unwrap();
}

#[test]
fn motor_csv_never_claims_an_existing_staging_entry() {
    let files = Files::new();
    let mut app = sim();
    motor(&mut app, MotorAction::Toggle);
    motor(&mut app, MotorAction::Run);
    let panel = &app.workspace.interactive.motor;
    let expected = panel.scope_csv().unwrap();
    assert!(expected.starts_with("t_s,speed_rad_s\n"));
    let dest = files.0.join("result.csv");
    let staging = files
        .0
        .join(format!(".motor-csv-{}.tmp", std::process::id()));
    fs::write(&dest, b"previous export").unwrap();
    fs::write(&staging, b"unrelated notes").unwrap();
    let collision = panel.export_csv(&dest);
    assert_eq!(fs::read(&staging).unwrap(), b"unrelated notes");
    assert_eq!(fs::read(&dest).unwrap(), b"previous export");
    assert!(collision.is_err());
    fs::remove_file(&staging).unwrap();
    let blocked = files.0.join("directory");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("important"), b"keep").unwrap();
    assert!(panel.export_csv(&blocked).is_err());
    assert_eq!(fs::read(blocked.join("important")).unwrap(), b"keep");
    assert!(!staging.exists());
    panel.export_csv(&dest).unwrap();
    assert_eq!(fs::read_to_string(dest).unwrap(), expected);
    assert!(!staging.exists());
}

#[test]
fn late_replacement_of_a_published_staging_name_survives_cleanup() {
    let files = Files::new();
    let destination = files.0.join("export.csv");
    let mut replaced = None;
    desktop_studio::path_requests::write_new_bytes_with_link(
        &destination,
        b"t_s,speed_rad_s\n0,0\n",
        false,
        |stage, target| {
            // After the complete payload reaches the target, a second writer
            // claims the old name before the publish helper can clean it up.
            fs::rename(stage, target)?;
            fs::write(stage, b"second writer")?;
            replaced = Some(stage.to_owned());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(fs::read(destination).unwrap(), b"t_s,speed_rad_s\n0,0\n");
    assert_eq!(fs::read(replaced.unwrap()).unwrap(), b"second writer");
}

#[track_caller]
fn near(value: f64, expected: f64, tol: f64) {
    assert!(
        (value - expected).abs() <= tol,
        "{value:e} vs {expected:e}, tolerance {tol:e}"
    );
}

fn tune(app: &mut App) {
    use MotorAction::*;
    for action in [
        Toggle,
        Target(1),
        Kp(1),
        Ki(1),
        Ki(1),
        Kd(-1),
        Scope,
        Scope,
        Run,
    ] {
        motor(app, action);
    }
}

#[test]
fn wired_voltage_and_overlay_follow_a_sampled_drive_from_rest() {
    let files = Files::new();
    let mut app = sim();
    let before = app.workspace.interactive.sim.solve_count;
    tune(&mut app);
    let graph = files.0.join("custom.bsg");
    let output = files.0.join("voltage only.csv");
    let panel = &mut app.workspace.interactive.motor;
    assert_eq!(panel.shown_channels(), [Channel::Voltage]);
    panel.save(&graph).unwrap();
    panel.export_csv(&output).unwrap();
    let csv = fs::read_to_string(&output).unwrap();
    assert_eq!(csv.lines().next(), Some("t_s,voltage_v"));
    assert_eq!(csv.lines().count(), 4002);
    motor(&mut app, MotorAction::Overlay);
    let panel = &app.workspace.interactive.motor;
    let overlay = panel.scope_csv().unwrap();
    let trace = panel.trace().unwrap();
    assert_eq!(trace.samples.len(), 4001);
    assert_eq!(
        overlay.lines().next(),
        Some("t_s,speed_rad_s,error_rad_s,voltage_v")
    );
    assert_eq!(overlay.lines().count(), 4002);

    // Exact zero-order-hold solution of the example's armature equations:
    // [speed,current]' = [[-2,50],[-10,-100]] [speed,current] + [0,100 V].
    // The two eigenvalues are -51 +/- sqrt(1901). The panel uses RK4.
    let dt = 0.001_f64;
    let k = 1901_f64.sqrt();
    let c = (-51. * dt).exp() * (k * dt).cosh();
    let s = (-51. * dt).exp() * (k * dt).sinh() / k;
    let (mut speed, mut current, mut previous, mut integral) = (0., 0., 0., 0.);
    for (i, (full, one)) in overlay.lines().skip(1).zip(csv.lines().skip(1)).enumerate() {
        let [time, w, error, v]: [f64; 4] = full
            .split(',')
            .map(|x| x.parse::<f64>().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let (t, voltage) = one.split_once(',').unwrap();
        assert_eq!(
            (t.parse::<f64>().unwrap(), voltage.parse::<f64>().unwrap()),
            (time, v)
        );
        near(time, i as f64 * dt, 1e-13);
        near(w, speed, 1e-6);
        near(error, 110. - w, 1e-12);
        near(trace.samples[i].current_a, current, 1e-6);
        assert_eq!(trace.samples[i].scope, v);
        let request = 1.4 * error + 2.2 * integral + 0.015 * (error - previous) / dt;
        near(v, request.clamp(-48., 48.), 1e-8);
        if request.abs() < 48. || request * error <= 0. {
            integral += dt * error;
        }
        previous = error;
        let dw = speed - v / 0.14;
        let di = current - v / 3.5;
        speed = v / 0.14 + c * dw + s * (49. * dw + 50. * di);
        current = v / 3.5 + c * di + s * (-10. * dw - 49. * di);
    }
    motor(&mut app, MotorAction::Scope);
    let edited = &mut app.workspace.interactive.motor;
    assert!(edited.export_csv(&output).is_err());
    assert_eq!(fs::read_to_string(&output).unwrap(), csv);
    edited.open(&graph).unwrap();
    edited.set_overlay(false);
    assert_eq!(edited.scope_csv().unwrap(), csv);
    fs::write(&graph, "invalid graph").unwrap();
    assert!(edited.open(&graph).is_err());
    assert_eq!(edited.scope_csv().unwrap(), csv);
    assert_eq!(app.workspace.interactive.sim.solve_count, before);
}

// The standalone transfer function consumes the supplied study. It has no
// motor diagram, beam selection or notebook inputs.
#[test]
fn proportional_control_csv_separates_continuous_and_sampled_response() {
    let files = Files::new();
    let mut db = AssetDb::new();
    let mut spec = ControlSimBridgeSpec {
        study_name: "firstorder".into(),
        plant: TransferFunctionSpec::new(vec![1.], vec![0.5, 1.]),
        feedback: None,
        mode: ControlMode::closed_loop_pid(3., 0., 0.),
        dt: 0.01,
        duration_s: 1.,
        bode_grid: FrequencyGridSpec {
            w_min: 0.01,
            w_max: 100.,
            points: 64,
        },
        compliance: ComplianceSpec::default(),
    };
    let out = run_control_sim_bridge(&spec, &files.0, &mut db).unwrap();
    assert!(out.is_stable);
    near(out.dc_gain.unwrap(), 0.75, 1e-12);
    assert!(!out.compliance.compliant);
    assert!(
        out.compliance
            .checks
            .iter()
            .any(|c| c.name == "max_steady_state_error" && !c.passed)
    );
    let csv = fs::read_to_string(&out.csv.path).unwrap();
    assert_eq!(
        db.get_by_uri(&out.csv.uri).unwrap().payload.as_slice(),
        csv.as_bytes()
    );
    let mut rows = csv.lines();
    assert_eq!(
        rows.next(),
        Some("t,reference,y_step,error,u_control,y_discrete")
    );
    assert_eq!(out.sample_count, 101);
    let (mut plant, mut previous) = (0., 0.);
    let retain = (-2. * spec.dt).exp();
    for k in 0..=100 {
        let [t, r, y, error, u, observed]: [f64; 6] = rows
            .next()
            .unwrap()
            .split(',')
            .map(|x| x.parse::<f64>().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        near(t, k as f64 * spec.dt, 1e-12);
        near(r, 1., 1e-12);
        near(y, 0.75 * (1. - (-8. * t).exp()), 1e-10);
        near(error, 1. - y, 1e-12);
        // The sampled controller sees the previous sample. The zero-order
        // hold publishes the plant output before advancing to the next sample.
        let command = 3. * (1. - previous);
        near(u, command, 1e-10);
        near(observed, plant, 1e-10);
        previous = plant;
        plant = retain * plant + (1. - retain) * command;
    }
    assert!(rows.next().is_none());
    let old = db.clone();
    let artifacts = [out.csv.path, out.plot_png.path, out.telemetry_json.path].map(|path| {
        let old = fs::read(&path).unwrap();
        (path, old)
    });
    spec.plant.den[0] = f64::NAN;
    assert!(run_control_sim_bridge(&spec, &files.0, &mut db).is_err());
    assert!(old.records().eq(db.records()));
    for (path, before) in artifacts {
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

fn book(app: &mut App, action: Book) -> Result<(), String> {
    app.execute_mode_ui_action(Action::Notebook(action))
}

#[test]
fn notebook_edit_recompute_publish_and_save_copy_remain_source_driven() {
    let files = Files::new();
    let input = files.0.join("scales.book");
    let source = "schema=matrix-notebook-v1\n%% data\ngain = 2\nx = [1 4 9 16]\n%% series plot=y\ny = gain * x\n";
    fs::write(&input, source).unwrap();
    let mut app = sim();
    let solves = app.workspace.interactive.sim.solve_count;
    app.open_notebook(&input).unwrap();
    assert_eq!(
        app.notebook_output().unwrap().value("y").unwrap().data,
        [2., 8., 18., 32.]
    );
    let mut db = AssetDb::new();
    let first = app.publish_notebook_output(&mut db).unwrap();
    let snapshot = db.clone();
    book(
        &mut app,
        Book::Focus {
            slot: 0,
            row: 0,
            col: 8,
        },
    )
    .unwrap();
    app.handle_event(Event::TextBackspace).unwrap();
    assert!(app.notebook_output().is_none());
    assert!(book(&mut app, Book::Run).is_err());
    assert!(book(&mut app, Book::SaveCopy).is_err());
    assert!(app.publish_notebook_output(&mut db).is_err());
    assert!(snapshot.records().eq(db.records()));
    assert_eq!(fs::read_to_string(&input).unwrap(), source);
    assert_eq!(fs::read_dir(&files.0).unwrap().count(), 1);
    app.handle_event(Event::TextChar('3')).unwrap();
    book(&mut app, Book::Run).unwrap();
    let next = app.publish_notebook_output(&mut db).unwrap();
    assert_eq!(next, first);
    let csv =
        std::str::from_utf8(db.get_by_uri(&next.csv_uri).unwrap().payload.as_slice()).unwrap();
    assert_eq!(
        csv,
        "variable,row,col,value\ngain,1,1,3\nx,1,1,1\nx,1,2,4\nx,1,3,9\nx,1,4,16\ny,1,1,3\ny,1,2,12\ny,1,3,27\ny,1,4,48\n"
    );
    assert_eq!(next.svg_uris.len(), 1);
    let svg = &db.get_by_uri(&next.svg_uris[0]).unwrap().payload;
    assert_eq!(
        svg.as_slice(),
        app.notebook_output()
            .unwrap()
            .plot("series")
            .unwrap()
            .svg
            .as_bytes()
    );
    book(&mut app, Book::Undo).unwrap();
    assert!(app.notebook_output().is_none());
    book(&mut app, Book::Redo).unwrap();
    assert_eq!(
        app.notebook_output().unwrap().value("gain").unwrap().data,
        [3.]
    );

    // An external edit must not be overwritten during Save Copy either.
    fs::write(&input, "outside edit").unwrap();
    assert!(
        book(&mut app, Book::SaveCopy)
            .unwrap_err()
            .contains("changed on disk")
    );
    assert_eq!(fs::read_to_string(&input).unwrap(), "outside edit");
    fs::write(&input, source).unwrap();
    book(&mut app, Book::SaveCopy).unwrap();
    let copies: Vec<_> = fs::read_dir(&files.0)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p != &input)
        .collect();
    assert_eq!(copies.len(), 1);
    let saved = source.replace("gain = 2", "gain = 3");
    assert_eq!(fs::read_to_string(&copies[0]).unwrap(), saved);
    assert_eq!(fs::read_to_string(&input).unwrap(), source);
    book(&mut app, Book::Fem).unwrap();
    assert_eq!(app.workspace.interactive.sim.solve_count, solves);
    drop(app);

    let mut cold = sim();
    cold.open_notebook(&copies[0]).unwrap();
    let rerun = cold.notebook_output().unwrap();
    assert_eq!(rerun.write(), saved);
    assert_eq!(rerun.outputs_csv().as_deref(), Some(csv));
    assert_eq!(rerun.plot("series").unwrap().svg.as_bytes(), svg.as_slice());
}

fn metric(text: &str, key: &str) -> f64 {
    text.split_whitespace()
        .filter_map(|field| field.split_once('='))
        .find(|&(k, _)| k == key)
        .unwrap_or_else(|| panic!("missing {key} in {text}"))
        .1
        .parse()
        .unwrap()
}

#[test]
fn fixed_benchmarks_and_field_previews_stay_separate_from_edited_sim_documents() {
    let mut app = sim();
    app.execute_mode_ui_action(Action::SimAdjustLoad(4.))
        .unwrap();
    let beam = app.workspace.interactive.sim.clone();
    assert_eq!(beam.load_kn, 16.);
    let beam_uri = "sim://fem/beam_solution.json";
    let artifact = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(beam_uri)
        .unwrap()
        .clone();
    tune(&mut app);
    let scoped = app.workspace.interactive.motor.scope_csv().unwrap();
    let tuning = app.workspace.interactive.motor.diagram().unwrap().tuning();
    assert_eq!(tuning.target_rad_s, 110.);
    motor(&mut app, MotorAction::Toggle);
    app.execute_mode_ui_action(Action::SimSuite(Suite::Toggle))
        .unwrap();
    app.execute_mode_ui_action(Action::SimSuite(Suite::RunSuite))
        .unwrap();
    let panel = &app.workspace.interactive.sim_suite;
    assert_eq!(panel.run_count(), 1);
    let output = panel.last_output().unwrap().clone();
    let db = &app.workspace.context.doc.db;
    assert_eq!(
        app.workspace.context.selected_uri.as_deref(),
        Some(SIM_SUITE_REPORT_URI)
    );
    assert_eq!(db.get_by_uri(beam_uri), Some(&artifact));
    let json = foundation::json::parse_json(
        std::str::from_utf8(&db.get_by_uri(SIM_SUITE_JSON_URI).unwrap().payload).unwrap(),
    )
    .unwrap();
    let rows = json.get("benchmarks").unwrap().as_array().unwrap();
    assert_eq!(rows.len(), 5);
    for (row, target) in rows.iter().zip(FaultTarget::ALL) {
        let result = output.report.result_for(target).unwrap();
        assert_eq!(row.get("target").unwrap().as_str(), Some(target.as_str()));
        assert_eq!(row.get("passed").unwrap().as_bool(), Some(true));
        assert_eq!(
            row.get("summary").unwrap().as_str(),
            Some(result.summary.as_str())
        );
    }
    let read = |solver, key| metric(&output.report.result_for(solver).unwrap().summary, key);
    // These use the suite's 1200 N cantilever and 100 rad/s controller.
    near(
        read(FaultTarget::Fem, "tip_w"),
        -1200. * 8. / (3. * 210e9 * 4e-6),
        1e-8,
    );
    near(
        read(FaultTarget::Multiphysics, "free_dl"),
        12e-6 * 2. * 100.,
        1e-10,
    );
    near(read(FaultTarget::BlockSim, "target"), 100., 1e-9);
    assert!(read(FaultTarget::MatrixLang, "stop220_atten_db") > 60.);
    near(read(FaultTarget::Cfd, "grid"), 32., 0.);
    assert!(read(FaultTarget::Cfd, "peak_div") <= 1e-5);
    for key in ["ghia_rms_u", "ghia_rms_v"] {
        assert!(read(FaultTarget::Cfd, key) < 0.03);
    }

    // A separate, shorter 24x24 flow supplies the picture. Likewise the
    // temperature picture depicts a heated 3D box, separate from the bar.
    let flow = &output.cfd_field;
    assert_eq!((flow.nx, flow.ny, flow.steps), (24, 24, 120));
    let field = json.get("cfd_field").unwrap();
    assert_eq!(field.get("steps").unwrap().as_f64(), Some(120.));
    assert_eq!(field.get("nx").unwrap().as_f64(), Some(24.));
    assert_eq!(flow.speed.len(), 24 * 24);
    let mut peak = 0_f64;
    for k in 0..24 * 24 {
        let magnitude = flow.u_center[k].hypot(flow.v_center[k]);
        near(flow.speed[k], magnitude, 1e-12);
        peak = peak.max(magnitude);
    }
    near(
        field.get("max_speed").unwrap().as_f64().unwrap(),
        peak,
        1e-6,
    );
    let thermal = &output.thermal_field;
    assert_eq!(thermal.size_m, [0.20, 0.08, 0.06]);
    near(thermal.generated_w, 240., 1e-6);
    near(thermal.heat_in_w[0], -249.6, 1e-6);
    near(thermal.heat_in_w[1], 9.6, 1e-6);
    for (uri, frame) in [
        (SIM_CFD_FRAME_URI, panel.cfd_frame()),
        (SIM_THERMAL_FRAME_URI, panel.thermal_frame()),
    ] {
        let image = &db.get_by_uri(uri).unwrap().payload;
        let pixels =
            mediaio::png::decode_png_raw(image, &mediaio::limits::DecodeLimits::standard_4k())
                .unwrap();
        assert_eq!(pixels.data, frame.unwrap().rgba);
    }
    let prior = db.clone();
    let error = app
        .execute_mode_ui_action(Action::SimSuite(Suite::InjectFault(FaultTarget::Fem)))
        .unwrap_err();
    assert!(error.contains("fem"), "{error}");
    let panel = &app.workspace.interactive.sim_suite;
    assert_eq!(panel.last_output(), Some(&output));
    assert_eq!(panel.run_count(), 1);
    assert!(panel.last_error().is_some());
    assert!(prior.records().eq(app.workspace.context.doc.db.records()));
    let live = &app.workspace.interactive;
    assert_eq!(live.sim.load_kn, beam.load_kn);
    assert_eq!(live.sim.solve_count, beam.solve_count);
    assert_eq!(live.sim.profile_y, beam.profile_y);
    assert_eq!(live.motor.diagram().unwrap().tuning(), tuning);
    assert_eq!(live.motor.scope_csv().unwrap(), scoped);
}

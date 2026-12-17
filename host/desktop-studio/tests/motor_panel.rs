#[path = "scratch/id.rs"]
mod scratch_id;

use block_sim::motor::{Scope, Tuning};
use desktop_studio::{
    DesktopStudioApp,
    modes_ui::{ModeUiAction, resolve_scratch_file},
    motor_panel::{MotorAction, MotorPanel, OVERLAY_CHANNELS},
    studio_shell::StudioId,
    viewport::{StudioFramebuffer, rgb},
};
use std::fs;

fn click(app: &mut DesktopStudioApp, x: i32, y: i32) {
    assert!(
        app.click_mode_ui(x, y).unwrap(),
        "missing control at {x},{y}"
    );
}

// Render and keep the frame as scratch PNG evidence.
fn save_frame<'a>(app: &'a mut DesktopStudioApp, name: &str) -> &'a StudioFramebuffer {
    app.step_and_render().unwrap();
    let fb = app.framebuffer();
    let bytes: Vec<_> = fb
        .pixels()
        .iter()
        .flat_map(|p| {
            let [a, r, g, b] = p.to_be_bytes();
            [r, g, b, a]
        })
        .collect();
    let png =
        mediaio::export_rgba_png_bytes(fb.width() as u32, fb.height() as u32, &bytes).unwrap();
    let path = resolve_scratch_file(&format!("motor-{}-{name}.png", std::process::id()));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, png).unwrap();
    println!("frame={}", path.display());
    fb
}

// Count columns occupied by the measured trace in the plot area. Axes,
// reference and text have different colours or lie outside this band.
fn trace_columns(app: &mut DesktopStudioApp, name: &str) -> usize {
    let fb = save_frame(app, name);
    let n = (425..1200)
        .filter(|&x| (120..580).any(|y| fb.pixels()[y * fb.width() + x] == rgb(85, 218, 205)))
        .count();
    println!("{name} trace_columns={n}");
    n
}

#[test]
fn ui_tunes_rewires_and_reopens_a_file_without_mutating_fem() {
    let mut app = DesktopStudioApp::new();
    println!("ADAPTER={}", app.gpu_adapter_name());
    app.select_studio(StudioId::SimAnalysis);
    let solves = app.workspace.interactive.sim.solve_count;
    click(&mut app, 265, 151);
    for (x, y) in [
        (290, 182),
        (290, 208),
        (290, 234),
        (290, 234),
        (250, 260),
        (240, 286),
    ] {
        click(&mut app, x, y);
    }
    let panel = &app.workspace.interactive.motor;
    let t = panel.diagram().unwrap().tuning();
    assert_eq!(
        t,
        Tuning {
            target_rad_s: 110.,
            kp: 1.4,
            ki: 2.2,
            kd: 0.015
        }
    );
    let trace = panel.trace().unwrap();
    assert!((trace.settled_s - 0.995).abs() < 1e-10);
    assert!((trace.samples[4000].scope - 109.97424061).abs() < 1e-6);
    assert!(trace_columns(&mut app, "speed") > 740);
    click(&mut app, 95, 286);
    assert!(app.workspace.interactive.motor.trace().is_none());
    assert_eq!(trace_columns(&mut app, "edited"), 0);
    click(&mut app, 240, 286);
    let path = resolve_scratch_file(&format!("motor-{}.bsg", scratch_id::unique_id()));
    app.workspace.interactive.motor.save(&path).unwrap();
    let mut fresh = MotorPanel::default();
    fresh.open(&path).unwrap();
    let d = fresh.diagram().unwrap();
    assert_eq!(d.tuning(), t);
    assert_eq!(d.scope(), Scope::Error);
    let s = &fresh.trace().unwrap().samples;
    assert_eq!(s[0].scope, 110.);
    assert!((s[4000].scope - 0.02575939).abs() < 1e-6);
    let before = d.write().unwrap();
    let good = path.with_extension("reopened.bsg");
    fresh.save(&good).unwrap();
    println!("roundtrip={}", good.display());
    assert_eq!(fs::read_to_string(&good).unwrap(), before);
    fresh.open(&path).unwrap();
    let cycle = before.replace("2.out,3.error", "3.voltage,3.error");
    fs::write(&path, &cycle).unwrap();
    assert!(fresh.open(&path).unwrap_err().contains("Cycle"));
    assert_eq!(fresh.diagram().unwrap().write().unwrap(), before);
    assert!(fresh.save(&path).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), cycle);
    fs::write(&path, before.replace("ki=2.2", "ki=0")).unwrap();
    assert!(fresh.open(&path).unwrap_err().contains("tracking failed"));
    assert_eq!(fresh.diagram().unwrap().write().unwrap(), before);
    assert_eq!(fresh.trace().unwrap().samples[0].scope, 110.);
    assert!(
        app.execute_mode_ui_action(ModeUiAction::Motor(MotorAction::Kp(100)))
            .is_err()
    );
    assert_eq!(
        app.workspace.interactive.motor.diagram().unwrap().tuning(),
        t
    );
    assert!(app.run_active_preset().is_err());
    // Turning integral action off loses regulation and must not leave an old plot.
    for _ in 0..11 {
        click(&mut app, 250, 234);
    }
    click(&mut app, 240, 286);
    assert!(
        app.mode_status.contains("tracking failed"),
        "{}",
        app.mode_status
    );
    assert!(app.workspace.interactive.motor.trace().is_none());
    assert_eq!(trace_columns(&mut app, "rejection"), 0);
    click(&mut app, 265, 151);
    assert!(!app.workspace.interactive.motor.visible());
    assert_eq!(app.workspace.interactive.sim.solve_count, solves);
}

// Render once and count columns holding each overlay colour inside the
// scope's clip rectangle (x 425..1200, y 133..603 at 1280x720). The overlay
// axis includes the near-zero error and drive, so the band reaches the
// bottom of the clip; the legend and value text lie outside it.
fn channel_columns(app: &mut DesktopStudioApp, name: &str) -> Vec<usize> {
    let fb = save_frame(app, name);
    let counts: Vec<_> = OVERLAY_CHANNELS
        .iter()
        .map(|&(_, _, colour)| {
            (425..1200)
                .filter(|&x| (120..604).any(|y| fb.pixels()[y * fb.width() + x] == colour))
                .count()
        })
        .collect();
    println!("{name} channel_columns={counts:?}");
    counts
}

#[test]
fn scope_overlay_draws_every_channel_and_exports_matching_csv() {
    let mut app = DesktopStudioApp::new();
    app.select_studio(StudioId::SimAnalysis);
    click(&mut app, 265, 151);
    let motor = |a| ModeUiAction::Motor(a);
    app.execute_mode_ui_action(motor(MotorAction::Run)).unwrap();
    assert!(
        app.mode_status.contains("Tracking passed"),
        "{}",
        app.mode_status
    );

    // Default view: the one wired signal (speed) and nothing in the other colours.
    let panel = &app.workspace.interactive.motor;
    assert!(!panel.overlay());
    assert_eq!(panel.shown_channels(), [Scope::Speed]);
    let single = panel.scope_csv().unwrap();
    assert!(single.starts_with("t_s,speed_rad_s\n0,0\n"));
    let columns = channel_columns(&mut app, "single");
    assert!(columns[0] > 740, "{columns:?}");
    assert_eq!(&columns[1..], [0, 0]);
    assert_eq!(trace_columns(&mut app, "single-legacy"), columns[0]);

    app.execute_mode_ui_action(motor(MotorAction::Overlay))
        .unwrap();
    assert!(app.mode_status.contains("overlay"), "{}", app.mode_status);
    let panel = &app.workspace.interactive.motor;
    assert!(panel.overlay());
    // Overlay is a view change: the passing run is kept.
    assert!(panel.trace().is_some());
    let columns = channel_columns(&mut app, "overlay");
    // Each of the three traces spans the whole 4 s time axis, so each colour
    // must fill the same column span as the single trace above (> 740), even
    // where the lines cross and a later trace covers an earlier one.
    for (i, n) in columns.iter().enumerate() {
        assert!(*n > 740, "channel {i} only in {n} columns: {columns:?}");
    }

    let panel = &app.workspace.interactive.motor;
    let trace = panel.trace().unwrap();
    let csv = panel.scope_csv().unwrap();
    let mut lines = csv.lines();
    assert_eq!(lines.next(), Some("t_s,speed_rad_s,error_rad_s,voltage_v"));
    let rows: Vec<Vec<f64>> = lines
        .map(|l| l.split(',').map(|c| c.parse().unwrap()).collect())
        .collect();
    assert_eq!(rows.len(), trace.samples.len());
    assert_eq!(rows.len(), 4001);
    for (row, s) in rows.iter().zip(&trace.samples) {
        assert_eq!(
            row,
            &[s.t_s, s.speed_rad_s, s.error_rad_s, s.voltage_v],
            "t={}",
            s.t_s
        );
    }
    // The scope column of the trace is the wired speed channel.
    assert!(
        rows.iter()
            .zip(&trace.samples)
            .all(|(r, s)| r[1] == s.scope)
    );
    assert_eq!(rows[4000][0], 4.);
    assert!((rows[4000][1] - 100.).abs() < 0.5);

    let path = resolve_scratch_file(&format!("motor-{}.csv", scratch_id::unique_id()));
    panel.export_csv(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), csv);
    println!("csv={}", path.display());
    app.execute_mode_ui_action(motor(MotorAction::ExportCsv))
        .unwrap();
    assert_eq!(app.mode_status, "Exported motor-scope.csv");

    // Back to the single wired channel; a changed diagram has nothing to export.
    app.execute_mode_ui_action(motor(MotorAction::Overlay))
        .unwrap();
    assert_eq!(channel_columns(&mut app, "single-again")[1..], [0, 0]);
    app.execute_mode_ui_action(motor(MotorAction::Kp(1)))
        .unwrap();
    assert!(app.workspace.interactive.motor.scope_csv().is_err());
}

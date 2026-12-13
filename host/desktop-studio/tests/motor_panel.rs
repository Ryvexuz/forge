use block_sim::motor::{Scope, Tuning};
use desktop_studio::{
    DesktopStudioApp,
    modes_ui::{ModeUiAction, resolve_scratch_file},
    motor_panel::{MotorAction, MotorPanel},
    studio_shell::StudioId,
    viewport::rgb,
};
use std::fs;

fn click(app: &mut DesktopStudioApp, x: i32, y: i32) {
    assert!(
        app.click_mode_ui(x, y).unwrap(),
        "missing control at {x},{y}"
    );
}

// Count columns occupied by the measured trace in the plot area. Axes,
// reference and text have different colours or lie outside this band.
fn trace_columns(app: &mut DesktopStudioApp, name: &str) -> usize {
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
    let n = (425..1200)
        .filter(|&x| (120..580).any(|y| fb.pixels()[y * fb.width() + x] == rgb(85, 218, 205)))
        .count();
    println!("{} trace_columns={n}", path.display());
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
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = resolve_scratch_file(&format!("motor-{stamp}.bsg"));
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

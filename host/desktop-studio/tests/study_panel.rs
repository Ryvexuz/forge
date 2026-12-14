use desktop_studio::{
    DesktopStudioApp,
    engineering_project::{EngineeringProject, Support},
    modes_ui::ModeUiAction,
    studio_shell::StudioId,
    win32_host::HostEvent,
};
use foundation::serial::{Envelope, Value, decode_binary, encode_binary};
use game_runtime::{play::FIXED_DT, win32_game::InputState};
use live_link::MaterialSpec;
use std::{env, fs, path::PathBuf, process::Command};

fn scratch(label: &str) -> PathBuf {
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = foundation::native::resolve_scratch_dir(None)
        .join(format!("study {label} {} {id}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}
fn click(app: &mut DesktopStudioApp, x: i32, y: i32) {
    for ev in [
        HostEvent::Click { x, y },
        HostEvent::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
        HostEvent::ViewportPointerUp,
    ] {
        assert!(app.handle_event(ev).unwrap());
    }
}
fn project(app: &DesktopStudioApp) -> &EngineeringProject {
    app.study_project().expect("missing study")
}
fn viewport(app: &mut DesktopStudioApp) -> Vec<u8> {
    app.step_and_render().unwrap();
    let fb = app.framebuffer();
    (128..632)
        .flat_map(|y| {
            let at = y * fb.width() + 357;
            fb.pixels()[at..at + 896]
                .iter()
                .flat_map(|p| p.to_le_bytes())
        })
        .collect()
}
fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-9, "{actual} vs {expected}");
}

#[test]
fn pointer_controls_drive_real_cad_fem_and_game() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Cad);
    click(&mut app, 260, 273);
    click(&mut app, 85, 151);
    let initial = viewport(&mut app);
    let old_step = project(&app).step_bytes().to_vec();
    let old_fem = project(&app).fem_bytes().to_vec();
    close(project(&app).level().entity().mass_kg, 25.92);
    click(&mut app, 286, 212);
    assert_eq!(project(&app).spec().dims_mm, [1100., 80., 120.]);
    let mass = 1.1 * 0.08 * 0.12 * 2700.;
    close(project(&app).level().entity().mass_kg, mass);
    assert_ne!(project(&app).step_bytes(), old_step);
    assert_ne!(project(&app).fem_bytes(), old_fem);
    assert_eq!(
        project(&app).level().source().part.source.metadata["step_sha256"],
        asset_db::sha256_hex(project(&app).step_bytes())
    );
    let mut reference = EngineeringProject::decode(&project(&app).encode().unwrap()).unwrap();
    let edited = viewport(&mut app);
    assert_ne!(
        asset_db::sha256_hex(&initial),
        asset_db::sha256_hex(&edited)
    );
    click(&mut app, 121, 495);
    let actual = viewport(&mut app);
    assert_eq!(project(&app).level().game().world.tick, 1);
    let dt = f64::from(FIXED_DT);
    close(
        project(&app).level().entity().pos[1],
        1.8 + dt * (12.96 / mass - 9.81 * dt),
    );
    reference.step(&InputState::default()).unwrap();
    let mut expected = vec![0; 896 * 504 * 4];
    reference.render(&mut expected, 896, 504).unwrap();
    assert_eq!(
        asset_db::sha256_hex(&actual),
        asset_db::sha256_hex(&expected)
    );
    let before = project(&app).level().game().player_pos;
    click(&mut app, 195, 495);
    assert_eq!(project(&app).level().game().world.tick, 16);
    assert_ne!(project(&app).level().game().player_pos, before);
    click(&mut app, 45, 494);
    app.step_and_render().unwrap();
    assert_eq!(project(&app).level().game().world.tick, 17);
    app.handle_event(HostEvent::TogglePause).unwrap();
    app.step_and_render().unwrap();
    assert_eq!(project(&app).level().game().world.tick, 17);
    click(&mut app, 262, 497);
    assert_eq!(project(&app).level().game().world.tick, 0);
    assert_eq!(project(&app).generation(), 2);
    assert!(
        viewport(&mut app) == edited,
        "reset altered the rendered spawn"
    );
    println!("panel and reference agree at tick 1 over 451584 BGRA pixels; edited mass {mass} kg");
}

#[test]
fn invalid_edits_and_mode_switches_leave_draft_intact() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert!(app.run_script_text("study_new").is_err());
    assert!(app.study_project().is_none());
    app.run_script_text("switch_mode cad\nstudy_new\nstudy_step 6")
        .unwrap();
    let draft = project(&app).encode().unwrap();
    for bad in [
        "study_new",
        "study_open missing.bs",
        "study_edit -100 80 120 0.5 cantilever steel",
        "study_edit 1000 80 120 NaN pin-roller steel",
        "study_edit 1000 80 120 1 free steel",
        "study_edit 1000 80 120 1 cantilever unknown",
        "study_step 0",
        "study_walk 601",
        "study_walk 1 2",
        "set_biome forest",
    ] {
        let e = app
            .run_script_text(bad)
            .err()
            .expect("unexpected command acceptance");
        println!("{bad} -> {e}");
        assert!(e.contains("script line 1"));
    }
    assert!(
        app.execute_mode_ui_action(ModeUiAction::CadExportStep)
            .is_err()
    );
    assert!(app.run_active_preset().is_err());
    let dir = scratch("blocked").join("game");
    assert!(app.export_portable_game_package(&dir, None).is_err());
    assert!(!dir.exists());
    click(&mut app, 85, 151);
    assert!(app.mode_status.contains("Save this study"));
    app.run_script_text("study_play\nswitch_mode model")
        .unwrap();
    app.step_and_render().unwrap();
    assert!(
        app.execute_mode_ui_action(ModeUiAction::StudyCommand("study_reset"))
            .is_err()
    );
    assert!(app.run_script_text("study_walk 1").is_err());
    app.run_script_text("switch_mode cad\nstudy_hide").unwrap();
    assert!(app.run_script_text("study_load 0.25").is_err());
    assert_eq!(project(&app).level().game().world.tick, 6);
    assert_eq!(project(&app).encode().unwrap(), draft);
    app.verify_invariants().unwrap();
}

// Deliberately replace the FEM bytes and re-sign the outer content digest.
// The UI must report the stale analysis, even for a syntactically valid file.
fn stale(bytes: &[u8]) -> Vec<u8> {
    let mut env = Envelope::from_value(&decode_binary(bytes).unwrap()).unwrap();
    let Value::Map(ref mut map) = env.data else {
        panic!("project fields")
    };
    let Value::Bytes(data) = map.get_mut("fem").unwrap() else {
        panic!("missing FEM")
    };
    data[0] ^= 1;
    map.remove("digest").unwrap();
    let hash = asset_db::sha256_hex(&encode_binary(&Value::Map(map.clone())).unwrap());
    map.insert("digest".into(), Value::Str(hash));
    encode_binary(&env.to_value()).unwrap()
}

#[test]
fn script_and_shortcuts_roundtrip_in_fresh_process() {
    const CHILD: &str = "STUDIO_PANEL_REOPEN_PID";
    if env::var_os(CHILD).is_some() {
        let folder = foundation::native::resolve_scratch_dir(None);
        let file = folder.join("rail example.bs");
        let bytes = fs::read(&file).unwrap();
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.run_script_text(&format!("switch_mode cad\nstudy_open {}", file.display()))
            .unwrap();
        let p = project(&app);
        assert_eq!(p.generation(), 2);
        assert_eq!(p.spec().material, MaterialSpec::structural_steel());
        assert_eq!(p.spec().support, Support::PinRoller);
        assert_eq!(p.spec().dims_mm, [1300., 110., 180.]);
        close(p.level().entity().mass_kg, 1.3 * 0.11 * 0.18 * 7850.);
        assert_eq!(p.level().game().world.tick, 0);
        assert_eq!(p.encode().unwrap(), bytes);
        app.handle_event(HostEvent::SaveLevel).unwrap();
        let quick = folder.join("study-0001.bs");
        assert_eq!(fs::read(&quick).unwrap(), bytes);
        app.run_script_text("study_step 9").unwrap();
        app.handle_event(HostEvent::LoadLevel).unwrap();
        assert_eq!(project(&app).level().game().world.tick, 0);
        app.run_script_text("study_step 3").unwrap();
        fs::write(folder.join("study-0002.bs"), stale(&bytes)).unwrap();
        click(&mut app, 201, 182);
        assert!(
            app.mode_status.contains("foreign FEM"),
            "{}",
            app.mode_status
        );
        assert_eq!(project(&app).level().game().world.tick, 3);
        assert_eq!(project(&app).encode().unwrap(), bytes);
        assert!(
            app.run_script_text(&format!("study_save {}", file.display()))
                .is_err()
        );
        assert_eq!(fs::read(file).unwrap(), bytes);
        return;
    }
    let folder = scratch("reopen");
    let file = folder.join("rail example.bs");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let out=app.run_script_text(&format!("switch_mode cad\nstudy_new\nstudy_edit 1300 110 180 1.25 pin-roller steel\nstudy_step 4\nstudy_save {}\nquery study",file.display())).unwrap();
    assert_eq!(out.executed_commands, 6);
    let (key, reply) = &out.queries[0];
    assert_eq!(key, "study");
    assert!(reply.contains("generation=2 dirty=false tick=4"), "{reply}");
    assert!(reply.contains(&asset_db::sha256_hex(project(&app).fem_bytes())));
    println!("{} {reply}", file.display());
    let result = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "script_and_shortcuts_roundtrip_in_fresh_process",
            "--nocapture",
        ])
        .env(CHILD, std::process::id().to_string())
        .env("FORGE_SCRATCH_DIR", &folder)
        .output()
        .unwrap();
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

use desktop_studio::{
    DesktopStudioApp,
    capability_pipeline::{execute_real_eda_drc, execute_real_eda_gerber},
    modes_ui::ModeUiAction,
    studio_shell::{EdaStudioState, StudioId},
    win32_host::HostEvent,
};
use std::{env, fs, path::PathBuf, process::Command};
fn board() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Eda);
    app
}

#[test]
fn erasing_copper_keeps_the_schematic_and_blocks_blank_export() {
    let mut app = board();
    app.execute_mode_ui_action(ModeUiAction::EdaClearTraces)
        .unwrap();
    let ws = &mut app.workspace;
    assert_eq!(
        ws.interactive.eda.drc_violations, 2,
        "both header nets are open"
    );
    assert!(execute_real_eda_gerber(&mut ws.interactive.eda, &mut ws.context.doc).is_err());
    assert!(
        ws.context
            .doc
            .db
            .get_by_uri("eda://boards/main_top.gbr")
            .is_none()
    );
    assert!(app.run_script_text("run_studio eda").is_err());
}

#[test]
fn bottom_copper_cannot_be_published_as_top() {
    let mut app = board();
    let ws = &mut app.workspace;
    let (_, top, _) =
        execute_real_eda_gerber(&mut ws.interactive.eda, &mut ws.context.doc).unwrap();
    ws.interactive.eda.toggle_layer();
    let (uri, bottom, _) =
        execute_real_eda_gerber(&mut ws.interactive.eda, &mut ws.context.doc).unwrap();
    assert_ne!(top, bottom);
    assert_eq!(uri, "eda://boards/main_bottom.gbr");
    assert!(
        ws.context
            .doc
            .db
            .get_by_uri("eda://boards/main_top.gbr")
            .is_some()
    );
}
#[test]
fn floating_copper_and_moved_pads_cannot_be_silently_accepted() {
    let mut eda = EdaStudioState::default();
    assert_eq!(execute_real_eda_drc(&mut eda).unwrap(), 0);
    assert!(eda.toggle_trace(7, 4));
    assert!(
        execute_real_eda_drc(&mut eda).unwrap() > 0,
        "unconnected island"
    );
    assert!(eda.toggle_trace(7, 4));
    eda.pads[0].x += 1;
    assert!(execute_real_eda_drc(&mut eda).is_err());
    eda.top_copper.clear();
    assert!(execute_real_eda_drc(&mut eda).is_err());
}
fn scratch(label: &str) -> PathBuf {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = foundation::native::resolve_scratch_dir(None)
        .join(format!("board {label} {} {t}", std::process::id()));
    fs::create_dir_all(&p).unwrap();
    p
}

fn click(app: &mut DesktopStudioApp, x: i32, y: i32) {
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

#[test]
fn grid_edits_unlock_bundle_only_after_connected_and_appear_in_both_views() {
    let mut app = board();
    click(&mut app, 62, 151);
    assert_eq!(app.workspace.interactive.eda.active_layer, 1);
    click(&mut app, 36, 174);
    click(&mut app, 135, 152);
    assert!(app.workspace.interactive.eda.drc_violations > 0);
    click(&mut app, 192, 150);
    assert_eq!(app.workspace.interactive.eda.drc_violations, 2);
    click(&mut app, 241, 151);
    assert!(app.mode_status.contains("DRC failed"));
    click(&mut app, 205, 405);
    click(&mut app, 94, 439);
    assert_eq!(app.workspace.interactive.eda.drc_violations, 0);
    assert!(app.workspace.interactive.eda.bottom_copper[2 * 16 + 5]);
    assert!(app.workspace.interactive.eda.top_copper[7 * 16 + 5]);
    click(&mut app, 32 + 5 * 17 + 8, 170 + 7 * 13 + 6);
    assert!(app.workspace.interactive.eda.drc_violations > 0);
    click(&mut app, 32 + 5 * 17 + 8, 170 + 7 * 13 + 6);
    assert_eq!(app.workspace.interactive.eda.drc_violations, 0);
    click(&mut app, 241, 151);
    let dir = PathBuf::from(app.mode_status.strip_prefix("Review bundle ").unwrap());
    for (layer, name) in [("top", "main_top.gbr"), ("bottom", "main_bottom.gbr")] {
        let asset = app
            .workspace
            .context
            .doc
            .db
            .get_by_uri(&format!("eda://boards/{name}"))
            .unwrap();
        assert_eq!(
            asset.payload.as_slice(),
            fs::read(dir.join(format!("{layer}.gbr"))).unwrap()
        );
    }
    app.step_and_render().unwrap();
    let frame = app.framebuffer();
    let at = |x: usize, y: usize| frame.pixels()[y * frame.width() + x];
    use desktop_studio::viewport::rgb;
    assert_eq!(at(585, 294), rgb(246, 153, 85));
    assert_eq!(at(585, 421), rgb(30, 72, 67));
    assert_eq!(at(1025, 294), rgb(30, 72, 67));
    assert_eq!(at(1025, 421), rgb(102, 186, 239));
    let rgba = frame
        .pixels()
        .iter()
        .flat_map(|p| {
            let [b, g, r, a] = p.to_le_bytes();
            [r, g, b, a]
        })
        .collect::<Vec<u8>>();
    fs::write(
        scratch("render").join("layers.png"),
        mediaio::export_rgba_png_bytes(1280, 720, &rgba).unwrap(),
    )
    .unwrap();
    println!("swapped bundle {}", dir.display());
}

#[test]
fn fresh_process_reopens_routing_and_detects_substituted_layer_or_hole() {
    const CHILD: &str = "STUDIO_BOARD_REOPEN_TEST";
    if let Some(dir) = env::var_os(CHILD) {
        let dir = PathBuf::from(dir);
        let mut app = board();
        app.run_script_text(&format!(
            "eda_open {}",
            dir.join("swap board.bspcb").display()
        ))
        .unwrap();
        let target = dir.join("second");
        let query = app
            .run_script_text(&format!("eda_export {}\nquery eda", target.display()))
            .unwrap();
        assert!(query.queries[0].1.contains("layer=bottom drc=0"));
        for entry in fs::read_dir(dir.join("first")).unwrap() {
            let f = entry.unwrap();
            assert_eq!(
                fs::read(f.path()).unwrap(),
                fs::read(target.join(f.file_name())).unwrap()
            );
        }
        let verify = format!("eda_verify {}", target.display());
        app.run_script_text(&verify).unwrap();
        for (name, from, to) in [
            ("top.gbr", "MOMM", "MOIN"),
            ("bottom.gbr", "X5580000", "X5580001"),
            ("holes.drl", "C0.700", "C0.800"),
            ("outline.gbr", "X39100000", "X39100010"),
        ] {
            let file = target.join(name);
            let text = fs::read_to_string(&file).unwrap();
            assert!(text.contains(from), "{name} missing {from}");
            fs::write(&file, text.replacen(from, to, 1)).unwrap();
            let e = app
                .run_script_text(&verify)
                .err()
                .expect("accepted altered layer");
            assert!(e.contains(name), "{e}");
            fs::write(file, text).unwrap();
        }
        app.run_script_text(&verify).unwrap();
        fs::write(target.join("other.gbr"), "stray").unwrap();
        assert!(app.run_script_text(&verify).is_err());
        return;
    }
    let root = scratch("reopen");
    let path = root.join("swap board.bspcb");
    let out = root.join("first");
    let mut app = board();
    let run=app.run_script_text(&format!("eda_clear\neda_route gnd top\neda_route vcc bottom\neda_save {}\neda_export {}\neda_verify {}",path.display(),out.display(),out.display())).unwrap();
    assert_eq!(run.executed_commands, 6);
    let bytes = fs::read(&path).unwrap();
    assert_eq!(bytes, fs::read(out.join("board.bspcb")).unwrap());
    assert!(
        app.run_script_text(&format!("eda_save {}", path.display()))
            .is_err()
    );
    assert!(
        app.run_script_text(&format!("eda_export {}", out.display()))
            .is_err()
    );
    assert_eq!(fs::read(path).unwrap(), bytes);
    let result = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "fresh_process_reopens_routing_and_detects_substituted_layer_or_hole",
            "--nocapture",
        ])
        .env(CHILD, &root)
        .output()
        .unwrap();
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    println!(
        "verified 4 layer faults, stray-file rejection, canonical roundtrip {}",
        root.display()
    );
}

#[test]
fn malformed_board_and_hidden_or_invalid_edits_leave_draft_alone() {
    let mut app = board();
    let root = scratch("draft");
    let file = root.join("draft.bspcb");
    app.run_script_text("eda_toggle 6 2").unwrap();
    assert!(app.workspace.interactive.eda.drc_violations > 0);
    app.run_script_text(&format!("eda_save {}", file.display()))
        .unwrap();
    app.run_script_text("eda_route vcc bottom").unwrap();
    let open = format!("eda_open {}", file.display());
    assert!(app.run_script_text(&open).is_err());
    app.run_script_text(&format!(
        "eda_save {}",
        root.join("alternate.bspcb").display()
    ))
    .unwrap();
    app.run_script_text(&open).unwrap();
    let draft = app.run_script_text("query eda").unwrap().queries;
    assert!(app.workspace.interactive.eda.drc_violations > 0);
    let bad = root.join("corrupt.bspcb");
    let mut bytes = fs::read(&file).unwrap();
    bytes[100] ^= 1;
    fs::write(&bad, bytes).unwrap();
    assert!(
        app.run_script_text(&format!("eda_open {}", bad.display()))
            .is_err()
    );
    for command in [
        "eda_toggle 16 2",
        "eda_toggle 13 7",
        "eda_route other top",
        "eda_layer wrong",
    ] {
        assert!(app.run_script_text(command).is_err(), "{command}");
    }
    app.select_studio(StudioId::Cad);
    assert!(app.run_script_text("eda_clear").is_err());
    assert!(
        app.execute_mode_ui_action(ModeUiAction::EdaClearTraces)
            .is_err()
    );
    app.select_studio(StudioId::Eda);
    assert_eq!(app.run_script_text("query eda").unwrap().queries, draft);
}

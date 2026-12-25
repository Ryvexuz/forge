//! Exercise the EDA window's file shortcuts and both board file formats.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp,
    eda_board_doc::EdaBoardDocument,
    modes_ui::resolve_scratch_file,
    path_requests::{AuthoringPathKind, PathRequestKind},
    studio_shell::StudioId,
    win32_host::{HostEvent, HostKey, translate_key_down},
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
use window_input::latency::FakeClock;

// The legacy quick open uses the latest .bspcb in the process scratch directory.
// Give it its own directory without changing the environment of parallel tests.
fn isolated(test: &str, check: impl FnOnce(&Path)) {
    const CHILD: &str = "FORGE_EDA_BOARD_SHORTCUT_TEST";
    if env::var(CHILD).as_deref() == Ok(test) {
        let root = PathBuf::from(env::var_os("FORGE_SCRATCH_DIR").unwrap());
        assert_eq!(resolve_scratch_file(""), root);
        return check(&root);
    }
    let root = scratch::create_dir(env::temp_dir(), "board-shortcuts");
    let result = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            &crate::child_test::exact(module_path!(), test),
            "--nocapture",
        ])
        .env(CHILD, test)
        .env("FORGE_SCRATCH_DIR", &root)
        .output()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success() && stdout.contains("1 passed"),
        "{stdout} {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn eda() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Eda);
    app
}

fn routed_board() -> EdaBoardDocument {
    let mut doc = EdaBoardDocument::reference_regulator_sensor_board().unwrap();
    assert_eq!(doc.route().unwrap().routed_nets, 7);
    doc
}

#[track_caller]
fn send(app: &mut DesktopStudioApp, event: HostEvent) {
    assert!(app.handle_window_event(event, &FakeClock::new(1_000)).0);
    assert_eq!(app.active_studio, StudioId::Eda);
}

#[track_caller]
fn key(app: &mut DesktopStudioApp, vk: u8, ctrl: bool, shift: bool) {
    let event = translate_key_down(HostKey {
        vk: vk.into(),
        ctrl,
        shift,
        captured: app.project_prompt().is_some(),
        ..HostKey::default()
    })
    .unwrap();
    send(app, event);
}

#[track_caller]
fn file_key(app: &mut DesktopStudioApp, vk: u8, expected: AuthoringPathKind) {
    key(app, vk, true, false);
    assert_eq!(
        app.path_requests.path_kind(),
        Some(expected.into()),
        "{}",
        app.mode_status
    );
}

fn enter_path(app: &mut DesktopStudioApp, path: &Path) {
    for _ in 0..app.path_requests.text().unwrap().chars().count() {
        key(app, 0x08, false, false);
    }
    for ch in path.to_str().unwrap().chars() {
        send(app, HostEvent::TextChar(ch));
    }
    key(app, 0x0d, false, false);
}

fn grid_files(root: &Path) -> Vec<PathBuf> {
    fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|file| file.extension().is_some_and(|ext| ext == "bspcb"))
        .collect()
}

#[test]
fn ctrl_s_saves_the_routed_board_and_ctrl_o_restores_its_actual_nets_and_pads() {
    isolated(
        "ctrl_s_saves_the_routed_board_and_ctrl_o_restores_its_actual_nets_and_pads",
        |root| {
            let mut app = eda();
            let mut original = routed_board();
            let drc = original.run_drc().unwrap();
            assert!(drc.passed && drc.violations.is_empty());
            let bytes = original.encode_bspcb2().unwrap();
            app.set_eda_board_doc(Some(original.clone()));
            let selection = app.workspace.context.selected_uri.clone();

            file_key(&mut app, b'S', AuthoringPathKind::SaveEdaBoard);
            assert!(
                app.path_requests
                    .text()
                    .unwrap()
                    .ends_with(&format!("{}.bspcb2", original.name))
            );
            let file = root.join("revised board v1.2.bspcb2");
            enter_path(&mut app, &root.join("revised board v1.2"));
            assert!(!app.path_requests.is_active(), "{}", app.mode_status);
            assert_eq!(fs::read(&file).unwrap(), bytes.as_bytes());
            assert_eq!(app.path_requests.last_completed().unwrap().path, file);
            assert!(grid_files(root).is_empty());

            // A second, clean document distinguishes a real open from a no-op.
            let empty = root.join("empty.bspcb2");
            EdaBoardDocument::new("blank", 20.0, 10.0)
                .unwrap()
                .save_new(&empty)
                .unwrap();
            file_key(&mut app, b'O', AuthoringPathKind::OpenEdaBoard);
            enter_path(&mut app, &empty);
            assert_eq!(app.eda_board_doc().unwrap().name, "blank");
            file_key(&mut app, b'O', AuthoringPathKind::OpenEdaBoard);
            enter_path(&mut app, &file);
            let reopened = app.eda_board_doc_mut().unwrap();
            assert_eq!(reopened.encode_bspcb2().unwrap(), bytes);
            assert_eq!(reopened.schematic.nets, original.schematic.nets);
            assert_eq!(reopened.board.netlist, original.board.netlist);
            let pads = reopened.board.resolved_pads().unwrap();
            assert!(!pads.is_empty());
            assert_eq!(pads, original.board.resolved_pads().unwrap());
            assert_eq!(reopened.run_drc().unwrap(), drc);
            assert_eq!(app.workspace.context.selected_uri, selection);
            assert!(grid_files(root).is_empty());
        },
    );
}

#[test]
fn ctrl_o_protects_edits_and_ctrl_s_waits_for_overwrite_confirmation() {
    isolated(
        "ctrl_o_protects_edits_and_ctrl_s_waits_for_overwrite_confirmation",
        |root| {
            let mut app = eda();
            let current = routed_board();
            app.set_eda_board_doc(Some(current.clone()));
            let file = root.join("previous.bspcb2");
            let previous = EdaBoardDocument::new("previous", 20.0, 10.0).unwrap();
            previous.save_new(&file).unwrap();
            let before = fs::read(&file).unwrap();

            file_key(&mut app, b'O', AuthoringPathKind::OpenEdaBoard);
            enter_path(&mut app, &file);
            assert!(
                app.path_requests
                    .error()
                    .unwrap()
                    .contains("Save the board")
            );
            key(&mut app, 0x1b, false, false);
            assert_eq!(app.eda_board_doc(), Some(&current));

            for cancel in [true, false] {
                file_key(&mut app, b'S', AuthoringPathKind::SaveEdaBoard);
                enter_path(&mut app, &file);
                assert!(app.path_requests.is_confirming_overwrite());
                assert_eq!(fs::read(&file).unwrap(), before);
                key(&mut app, if cancel { 0x1b } else { 0x0d }, false, false);
                assert!(!app.path_requests.is_active());
                if cancel {
                    assert_eq!(fs::read(&file).unwrap(), before);
                    file_key(&mut app, b'O', AuthoringPathKind::OpenEdaBoard);
                    enter_path(&mut app, &file);
                    assert!(
                        app.path_requests
                            .error()
                            .unwrap()
                            .contains("Save the board")
                    );
                    key(&mut app, 0x1b, false, false);
                }
            }
            assert_eq!(
                fs::read_to_string(&file).unwrap(),
                current.encode_bspcb2().unwrap()
            );
            assert!(
                app.path_requests
                    .last_completed()
                    .unwrap()
                    .overwrote_existing
            );
            assert_eq!(app.eda_board_doc(), Some(&current));
            assert!(grid_files(root).is_empty());
            key(&mut app, b'S', true, true);
            assert_eq!(
                app.path_requests.kind(),
                Some(PathRequestKind::ProjectSaveAs)
            );
            key(&mut app, 0x1b, false, false);
        },
    );
}

#[test]
fn scratch_shortcuts_and_explicit_grid_actions_still_use_bspcb() {
    isolated(
        "scratch_shortcuts_and_explicit_grid_actions_still_use_bspcb",
        |root| {
            let mut app = eda();
            app.run_script_text("eda_clear\neda_route vcc bottom\neda_route gnd top")
                .unwrap();
            let edited = app.workspace.interactive.eda.clone();
            key(&mut app, b'S', true, false);
            assert!(!app.path_requests.is_active());
            let paths = grid_files(root);
            assert_eq!(paths.len(), 1);
            let bytes = fs::read(&paths[0]).unwrap();
            assert!(bytes.starts_with(b"BSPCB1 HEADER2_MM\n"));

            let mut reopened = eda();
            assert_ne!(
                reopened.workspace.interactive.eda.top_copper,
                edited.top_copper
            );
            key(&mut reopened, b'O', true, false);
            let grid = &reopened.workspace.interactive.eda;
            assert_eq!(grid.top_copper, edited.top_copper);
            assert_eq!(grid.bottom_copper, edited.bottom_copper);
            assert_eq!(grid.active_layer, edited.active_layer);
            assert_eq!(grid.drc_violations, 0);
            assert!(reopened.eda_board_doc().is_none());
            let doc = routed_board();
            reopened.set_eda_board_doc(Some(doc.clone()));
            key(&mut reopened, b'L', true, false);
            let files = grid_files(root);
            assert_eq!(files.len(), 2);
            for path in files {
                assert_eq!(fs::read(path).unwrap(), bytes);
            }
            let mut active = eda();
            active.set_eda_board_doc(Some(doc.clone()));
            key(&mut active, b'L', true, true);
            assert_eq!(
                active.workspace.interactive.eda.top_copper,
                edited.top_copper
            );
            assert_eq!(
                active.workspace.interactive.eda.bottom_copper,
                edited.bottom_copper
            );
            assert_eq!(active.eda_board_doc(), Some(&doc));
            let copy = root.join("explicit.bspcb");
            active
                .run_script_text(&format!(
                    "eda_save {}\neda_open {}",
                    copy.display(),
                    copy.display()
                ))
                .unwrap();
            assert_eq!(fs::read(copy).unwrap(), bytes);
            assert_eq!(active.eda_board_doc(), Some(&doc));
        },
    );
}

#[test]
fn direct_fab_export_to_an_existing_directory_keeps_the_original_report_and_selection() {
    let root = scratch::create_dir(env::temp_dir(), "board-existing");
    let mut app = eda();
    let mut board = routed_board();
    board.last_erc_passed = None;
    board.last_drc_report = None;
    app.set_eda_board_doc(Some(board.clone()));
    let db = &mut app.workspace.context.doc.db;
    let initial_count = db.asset_count();
    let sid = db.subscribe("fab output", None);
    let selection = app.workspace.context.selected_uri.clone();
    let result = app.run_script_text(&format!("eda_doc_export {}", root.display()));
    assert!(result.is_err());
    assert!(fs::read_dir(&root).unwrap().next().is_none());
    fs::remove_dir(root).unwrap();
    assert_eq!(app.workspace.context.selected_uri, selection);
    assert_eq!(app.workspace.context.doc.db.asset_count(), initial_count);
    assert!(app.workspace.context.doc.db.drain_events(sid).is_empty());
    assert_eq!(
        app.eda_board_doc().unwrap().last_drc_report,
        board.last_drc_report
    );
    assert_eq!(app.eda_board_doc(), Some(&board));
}

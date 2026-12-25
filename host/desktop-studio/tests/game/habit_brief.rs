//! Node 5.3: the Studio Habit editor accepts a text brief (`agent_api::level_brief::plan`)
//! as one undoable layout edit, and the result saves and plays like hand-placed marks.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App, modes_ui::ModeUiAction as UI, studio_shell::StudioMode,
    win32_host::HostEvent as E,
};
use std::fs;

const GRID_RUN: &str = "Create Grid Run
Start at 0 16
Place crystal North at 0 8
Place crystal South at 0 0
Place prop Gate at 10 4
Play forward for 300 ticks";

fn click(app: &mut App, x: i32, y: i32) {
    assert!(app.handle_event(E::Click { x, y }).unwrap());
    assert!(
        app.handle_event(E::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false
        })
        .unwrap()
    );
    assert!(app.handle_event(E::ViewportPointerUp).unwrap());
}

fn enter(app: &mut App) {
    app.handle_event(E::FunctionKey(3)).unwrap();
    assert_eq!(app.workspace.active_mode, StudioMode::Engine);
    click(app, 87, 282);
    assert!(app.mode_status.contains("Habit"), "{}", app.mode_status);
}

#[test]
fn studio_editor_applies_a_grid_brief_as_one_undoable_edit_and_plays_it() {
    let mut app = App::new_cpu_preview();
    assert!(
        app.habit_load_brief(GRID_RUN)
            .unwrap_err()
            .contains("Level Editor")
    );
    app.execute_mode_ui_action(UI::ImageApplyProcGraph).unwrap();
    let dir = scratch::create_dir(foundation::native::resolve_scratch_dir(None), "habit-brief");
    app.open_trail_folder(&dir).unwrap();
    click(&mut app, 1100, 580);
    enter(&mut app);

    // Off-grid and malformed briefs are refused without touching the layout.
    let off_grid = GRID_RUN.replace("Start at 0 16", "Start at 1.5 16");
    assert!(
        app.habit_load_brief(&off_grid)
            .unwrap_err()
            .contains("grid")
    );
    assert!(app.habit_load_brief("Place crystal X at 0 0").is_err());
    app.handle_event(E::SaveLevel).unwrap();
    assert!(app.mode_status.contains("spawn"), "{}", app.mode_status);

    app.habit_load_brief(GRID_RUN).unwrap();
    assert_eq!(app.mode_status, "Brief  /  Grid Run  (4 marks)");
    // One undo removes the whole brief; redo restores it.
    app.handle_event(E::Undo).unwrap();
    app.handle_event(E::SaveLevel).unwrap();
    assert!(app.mode_status.contains("spawn"), "{}", app.mode_status);
    app.handle_event(E::Redo).unwrap();

    app.handle_event(E::TogglePlaytest).unwrap();
    assert!(app.mode_status.contains("0/2"), "{}", app.mode_status);
    for _ in 0..60 {
        app.handle_event(E::PlaytestMove {
            forward: 1.,
            right: 0.,
        })
        .unwrap();
        if app.mode_status.contains("2/2") {
            break;
        }
    }
    assert!(app.mode_status.contains("2/2"), "{}", app.mode_status);
    app.handle_event(E::TogglePlaytest).unwrap();
    app.handle_event(E::SaveLevel).unwrap();
    assert!(app.mode_status.contains("Saved"), "{}", app.mode_status);
    let level = fs::read_to_string(dir.join("trail-001/level.habit")).unwrap();
    assert_eq!(level.lines().filter(|l| l.starts_with("node,")).count(), 4);
    assert!(
        dir.join("trail-001/run.txt").is_file(),
        "the completed run was not kept"
    );
}

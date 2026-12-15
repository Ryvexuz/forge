use desktop_studio::{
    DesktopStudioApp as App, modes_ui::ModeUiAction as UI, studio_shell::StudioMode,
    win32_host::HostEvent as E,
};
use std::{fs, process::Command};

fn unique_dir() -> std::path::PathBuf {
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = foundation::native::resolve_scratch_dir(None)
        .join(format!("habit-{}-{suffix}", std::process::id()));
    fs::create_dir_all(&path).unwrap();
    path
}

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
    assert!(
        app.mode_status.contains("Habit"),
        "No Habit editor entry in Engine. Status = {}",
        app.mode_status
    );
}
#[test]
fn author_on_a_blank_field_resume_in_another_process_and_reedit() {
    let mut app = App::new_cpu_preview();
    const KEY: &str = "HABIT_REOPEN_CHILD";
    if let Some(folder) = std::env::var_os(KEY) {
        app.open_trail_folder(std::path::Path::new(&folder))
            .unwrap();
        app.handle_event(E::LoadLevel).unwrap();
        assert!(app.mode_status.contains("Opened"), "{}", app.mode_status);
        assert!(
            app.workspace
                .context
                .doc
                .db
                .get_by_uri("textures://hero/painted_albedo.png")
                .is_none()
        );
        app.handle_event(E::TogglePlaytest).unwrap();
        assert!(app.mode_status.contains("0/1"), "{}", app.mode_status);
        for _ in 0..15 {
            app.handle_event(E::PlaytestMove {
                forward: 1.,
                right: 0.,
            })
            .unwrap();
            if app.mode_status.contains("1/1") {
                break;
            }
        }
        assert!(app.mode_status.contains("1/1"), "{}", app.mode_status);
        app.handle_event(E::TogglePlaytest).unwrap();
        click(&mut app, 110, 252);
        click(&mut app, 732, 366);
        app.handle_event(E::SaveLevel).unwrap();
        assert!(app.mode_status.contains("Saved"), "{}", app.mode_status);
        println!("Habit replayed and edited without replacing the canvas");
        return;
    }
    app.execute_mode_ui_action(UI::ImageApplyProcGraph).unwrap();
    let hero = app.workspace.interactive.paint.pixels.clone();
    let dir = unique_dir();
    app.open_trail_folder(&dir).unwrap();
    click(&mut app, 1100, 580);
    enter(&mut app);
    app.handle_event(E::SaveLevel).unwrap();
    assert!(app.mode_status.contains("spawn"), "{}", app.mode_status);
    click(&mut app, 660, 426);
    click(&mut app, 108, 202);
    click(&mut app, 660, 366);
    app.step_and_render().unwrap();
    let fb = app.framebuffer();
    assert_eq!(fb.pixels()[426 * fb.width() + 660], 0xff6be1bc);
    assert_eq!(fb.pixels()[366 * fb.width() + 660], 0xffffc055);
    app.handle_event(E::Undo).unwrap();
    app.handle_event(E::TogglePlaytest).unwrap();
    assert!(app.mode_status.contains("crystal"), "{}", app.mode_status);
    app.handle_event(E::Redo).unwrap();
    app.handle_event(E::SaveLevel).unwrap();
    assert!(app.mode_status.contains("Saved"), "{}", app.mode_status);
    assert_eq!(app.workspace.interactive.paint.pixels, hero);
    let path = dir.join("trail-001/level.habit");
    let prior = fs::read_to_string(&path).unwrap();
    assert_eq!(prior.lines().filter(|l| l.starts_with("node,")).count(), 2);
    let r = Command::new(std::env::current_exe().unwrap())
        .env(KEY, &dir)
        .args([
            "--exact",
            "author_on_a_blank_field_resume_in_another_process_and_reedit",
            "--nocapture",
        ])
        .output()
        .unwrap();
    assert!(r.status.success(), "{r:?}");
    let stdout = String::from_utf8(r.stdout).unwrap();
    assert!(stdout.contains("Habit replayed and edited"));
    println!("{stdout}");
    assert_eq!(fs::read_to_string(&path).unwrap(), prior);
    let revised = fs::read_to_string(dir.join("trail-002/level.habit")).unwrap();
    assert_eq!(
        revised.lines().filter(|l| l.starts_with("node,")).count(),
        3
    );
    assert!(revised.contains(",prop,12,0,"));
}

#[test]
fn malformed_copy_hidden_draft_and_legacy_exports_are_isolated() {
    let mut a = App::new_cpu_preview();
    let dir = unique_dir();
    let action = |a: &mut App, cmd| a.execute_mode_ui_action(UI::Habit(cmd));
    use desktop_studio::habit_editor::Action::*;
    assert!(action(&mut a, Enter).is_err());
    a.open_trail_folder(&dir).unwrap();
    let wrong = dir.join("wrong");
    assert!(
        a.export_portable_game_package(&wrong, None)
            .unwrap_err()
            .contains("Habit")
    );
    assert!(
        a.export_level_to_path(&wrong)
            .unwrap_err()
            .contains("Habit")
    );
    assert!(
        a.run_script_text(&format!("save_session {}", wrong.display()))
            .unwrap_err()
            .contains("Level Editor")
    );
    assert!(!wrong.exists());
    click(&mut a, 660, 426);
    assert!(action(&mut a, Place(1, 0)).is_err());
    click(&mut a, 100, 202);
    click(&mut a, 660, 366);
    assert!(action(&mut a, Save).unwrap_err().contains("Paint"));
    assert!(action(&mut a, Open).is_err());
    assert!(a.open_trail_folder(&dir).is_err());
    assert!(dir.read_dir().unwrap().next().is_none());
    a.handle_event(E::FunctionKey(2)).unwrap();
    assert!(action(&mut a, Reset).is_err());
    assert!(a.handle_event(E::Close).unwrap());
    a.step_and_render().unwrap();
    assert!(a.handle_event(E::TextEnter).unwrap());
    a.execute_mode_ui_action(UI::ImageApplyProcGraph).unwrap();
    a.handle_event(E::FunctionKey(3)).unwrap();
    click(&mut a, 100, 302);
    click(&mut a, 540, 366);
    action(&mut a, Save).unwrap();
    let level = dir.join("trail-001/level.habit");
    let text = fs::read_to_string(&level).unwrap();
    assert!(text.contains("stamp,-20,0,0,6,0.5"));
    fs::write(&level, text.replace("crystal,0,0", "crystal,2,0")).unwrap();
    assert!(action(&mut a, Open).unwrap_err().contains("checksum"));
    action(&mut a, Save).unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("trail-002/level.habit")).unwrap(),
        text
    );
    action(&mut a, Reset).unwrap();
    action(&mut a, Open).unwrap();
    action(&mut a, Play).unwrap();
    // Compare the complete embedded image against the runtime's host-controlled
    // view of this saved scene. The standalone player still draws its own HUD.
    let project = game_editor::HabitProject::from_text(&text).unwrap();
    let scene = project.scene.export_playable_level(&project.name);
    let mut game = game_runtime::play::PlayableGame::from_habit(&scene).unwrap();
    let mut expected = vec![0; 640 * 360 * 4];
    let doc = &mut a.workspace.context.doc;
    game.render_preview_with_document(doc, 1, &mut expected, 640, 360)
        .unwrap();
    let mut standalone = vec![0; expected.len()];
    project
        .start_pie(doc)
        .unwrap()
        .render(doc, &mut standalone, 640, 360)
        .unwrap();
    let differences = |left: &[u8], right: &[u8]| {
        assert_eq!(left.len(), right.len());
        left.as_chunks::<4>()
            .0
            .iter()
            .zip(right.as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count()
    };
    let hud = differences(&standalone, &expected);
    assert!(hud > 0, "standalone controls missing");
    a.step_and_render().unwrap();
    let fb = a.framebuffer();
    let displayed: Vec<u8> = fb
        .pixels()
        .chunks_exact(fb.width())
        .skip(180)
        .take(360)
        .flat_map(|row| row[340..980].iter().flat_map(|p| p.to_le_bytes()))
        .collect();
    let mismatch = differences(&displayed, &expected);
    println!("Habit preview pixels=230400 standalone_delta={hud} display_delta={mismatch}");
    assert_eq!(mismatch, 0, "unexpected player overlays inside Studio");
    assert!(action(&mut a, Undo).is_err());
    assert!(action(&mut a, Save).is_err());
    action(&mut a, Play).unwrap();
    assert!(!a.handle_event(E::Close).unwrap());
}

#[test]
fn completed_run_survives_a_copy_and_stops_at_the_pickup_tick() {
    use desktop_studio::habit_editor::{Action::*, Tool};
    let dir = unique_dir();
    let mut app = App::new_cpu_preview();
    app.execute_mode_ui_action(UI::ImageApplyProcGraph).unwrap();
    app.open_trail_folder(&dir).unwrap();
    let do_it = |a: &mut App, command| a.execute_mode_ui_action(UI::Habit(command)).unwrap();
    for op in [Place(0, 10), Select(Tool::Crystal), Place(0, 0), Save, Play] {
        do_it(&mut app, op);
    }
    assert!(!dir.join("trail-001/run.txt").exists());
    for _ in 0..5 {
        do_it(&mut app, Move(1, 0));
    }
    assert!(app.mode_status.contains("1/1"), "{}", app.mode_status);
    do_it(&mut app, Play);
    do_it(&mut app, Save);
    let run = dir.join("trail-002/run.txt");
    assert!(run.is_file(), "no replay saved with the completed trail");
    let script = fs::read_to_string(&run).unwrap();
    let inputs = game_editor::HabitProject::replay_inputs(&script).unwrap();
    assert_eq!(
        inputs.len(),
        43,
        "completion precedes the end of movement five"
    );
    assert!(
        inputs
            .iter()
            .all(|i| i.forward && i.sprint && !i.left && !i.right && !i.backward)
    );
    let project = game_editor::HabitProject::from_text(
        &fs::read_to_string(dir.join("trail-002/level.habit")).unwrap(),
    )
    .unwrap();
    let mut pie = project.start_pie(&mut app.workspace.context.doc).unwrap();
    for input in inputs {
        assert_eq!(pie.game().score(), 0, "extra input after completion");
        pie.step(&input);
    }
    assert_eq!(pie.game().score(), 1);
    println!(
        "completed trail at tick 43, position {:?}",
        pie.game().player_pos
    );
    let mut next = App::new_cpu_preview();
    next.open_trail_folder(&dir).unwrap();
    do_it(&mut next, Open);
    do_it(&mut next, Save);
    assert_eq!(
        fs::read_to_string(dir.join("trail-003/run.txt")).unwrap(),
        script
    );
    do_it(&mut next, Select(Tool::Prop));
    do_it(&mut next, Place(12, 0));
    do_it(&mut next, Save);
    assert!(!dir.join("trail-004/run.txt").exists());
    fs::copy(run, dir.join("trail-004/run.txt")).unwrap();
    assert!(
        next.execute_mode_ui_action(UI::Habit(Open))
            .unwrap_err()
            .contains("checksum")
    );
}

#[test]
fn portable_source_keeps_the_saved_canvas_and_real_strafe_inputs() {
    use desktop_studio::habit_editor::{Action::*, Tool};
    let dir = unique_dir();
    let dest = dir.join("inputs");
    let mut app = App::new_cpu_preview();
    app.execute_mode_ui_action(UI::ImageApplyProcGraph).unwrap();
    let original = app.workspace.interactive.paint.pixels.clone();
    app.open_trail_folder(&dir).unwrap();
    let cmd = |a: &mut App, op| a.execute_mode_ui_action(UI::Habit(op)).unwrap();
    for op in [
        Place(0, 10),
        Select(Tool::Crystal),
        Place(0, 0),
        Place(8, 0),
        Save,
    ] {
        cmd(&mut app, op);
    }
    click(&mut app, 1100, 316);
    assert!(
        app.mode_status.contains("Finish the trail"),
        "{}",
        app.mode_status
    );
    cmd(&mut app, Play);
    // X to back up, then W to the first pickup and D across the field.
    cmd(&mut app, Move(-1, 0));
    for _ in 0..6 {
        cmd(&mut app, Move(1, 0));
    }
    assert!(app.mode_status.contains("1/2"), "{}", app.mode_status);
    for _ in 0..5 {
        cmd(&mut app, Move(0, 1));
    }
    assert!(app.mode_status.contains("2/2"), "{}", app.mode_status);
    cmd(&mut app, Play);
    assert!(
        app.stage_trail_game(&dest)
            .unwrap_err()
            .contains("Save Copy")
    );
    cmd(&mut app, Save);
    let mut other = App::new_cpu_preview();
    other.open_trail_folder(&dir).unwrap();
    cmd(&mut other, Open);
    click(&mut other, 1100, 316);
    assert!(
        other.mode_status.contains("master.wav"),
        "{}",
        other.mode_status
    );
    let master = dir.join("master.wav");
    fs::write(&master, mediaio::encode_pcm16_wav_bytes(44100, &[1; 300])).unwrap();
    assert!(
        other
            .stage_trail_game(&dest)
            .unwrap_err()
            .contains("stereo")
    );
    assert!(!dest.exists());
    let stereo = [1000i16, -2100].repeat(735);
    fs::write(
        &master,
        mediaio::encode_pcm16_stereo_wav_bytes(44100, &stereo),
    )
    .unwrap();
    other.stage_trail_game(&dest).unwrap();
    assert_eq!(
        fs::read(dest.join("music.s16le")).unwrap(),
        stereo
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        fs::read(dest.join("hero.rgba")).unwrap(),
        original.as_flattened()
    );
    assert!(
        other
            .workspace
            .context
            .doc
            .db
            .get_by_uri("textures://hero/painted_albedo.png")
            .is_none()
    );
    let saved = dir.join("trail-002");
    let recorded = fs::read_to_string(saved.join("run.txt")).unwrap();
    assert!(
        fs::read_to_string(dest.join("controls.txt"))
            .unwrap()
            .ends_with(&recorded)
    );
    let inputs = game_editor::HabitProject::replay_inputs(&recorded).unwrap();
    assert!(inputs[..10].iter().all(|i| i.backward && !i.forward));
    assert!(inputs[10..70].iter().all(|i| i.forward && !i.right));
    assert!(
        inputs.len() > 70
            && inputs[70..]
                .iter()
                .all(|i| i.right && i.sprint && !i.forward)
    );
    let level = fs::read_to_string(saved.join("level.habit")).unwrap();
    let mut run = game_editor::HabitProject::from_text(&level)
        .unwrap()
        .start_pie(&mut app.workspace.context.doc)
        .unwrap();
    let mut pickups = Vec::new();
    for (t, input) in inputs.iter().enumerate() {
        assert!(run.game().score() < 2);
        run.step(input);
        if run.game().score() > pickups.len() {
            pickups.push(t + 1);
        }
    }
    assert_eq!(pickups, [63, 93]);
    println!(
        "strafe pickups {pickups:?}, end {:?}",
        run.game().player_pos
    );
    let fresh = dir.join("new");
    // Even with a recomputed checksum a recording must finish on its last tick.
    let hashes = fs::read_to_string(saved.join("hashes.txt")).unwrap();
    for (bad, reason) in [
        ("10 W+\n".to_owned(), "Incomplete"),
        (format!("{recorded}1 D+\n"), "after the final pickup"),
    ] {
        let seal = hashes.replace(
            &asset_db::sha256_hex(recorded.as_bytes()),
            &asset_db::sha256_hex(bad.as_bytes()),
        );
        fs::write(saved.join("hashes.txt"), seal).unwrap();
        fs::write(saved.join("run.txt"), bad).unwrap();
        let error = other.stage_trail_game(&fresh).unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert!(!fresh.exists());
    }
    fs::write(saved.join("hashes.txt"), hashes).unwrap();
    fs::write(saved.join("run.txt"), recorded).unwrap();
    fs::write(saved.join("art.bssession"), b"bad art").unwrap();
    assert!(
        other
            .stage_trail_game(&fresh)
            .unwrap_err()
            .contains("checksum")
    );
    assert!(!fresh.exists());
    // A different editor's newer, valid copy must not silently replace ours.
    cmd(&mut app, Save);
    assert!(
        other
            .stage_trail_game(&fresh)
            .unwrap_err()
            .contains("Open Last")
    );
    assert!(!fresh.exists());
}

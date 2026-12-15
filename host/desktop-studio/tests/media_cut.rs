use daw::project::Project;
use desktop_studio::{
    DesktopStudioApp as App, modes_ui::ModeUiAction as A, orchard::project::Cut,
    resolve_studio_ffmpeg, studio_shell::StudioId, viewport::rgb, win32_host::HostEvent as E,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::SystemTime,
};
use timeline::time::{TICKS_PER_SECOND, Time};

#[test]
fn cut_activation_requires_an_explicit_directory() {
    let cli = env!("CARGO_BIN_EXE_broadsword-studio");
    let help = Command::new(cli).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8(help.stdout).unwrap().contains("--cut"));
    for args in [vec!["--cut"], vec!["--cut", "project", "--play"]] {
        let invalid = Command::new(cli).args(args).output().unwrap();
        assert!(!invalid.status.success());
        assert!(String::from_utf8(invalid.stderr).unwrap().contains("--cut"));
    }
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    assert!(app.click_mode_ui(267, 320).unwrap());
    assert!(app.mode_status.contains("--cut"), "{}", app.mode_status);
}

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

// Produce a real tagged 104-frame reel and a recorded cue without a live device.
fn project() -> PathBuf {
    let root = foundation::native::resolve_scratch_dir(None).join(format!(
        "cut test {} {}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let frame = root.join("plate.yuv");
    let mut bytes = vec![128; 768 * 432 * 3 / 2];
    bytes[..768 * 432].fill(42);
    fs::write(&frame, bytes).unwrap();
    let reel = root.join("01.mp4");
    let signal = "h264_metadata=colour_primaries=1:transfer_characteristics=13:matrix_coefficients=1:video_full_range_flag=0";
    let output = Command::new(resolve_studio_ffmpeg().unwrap())
        .args([
            "-v",
            "error",
            "-n",
            "-stream_loop",
            "103",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            "-s",
            "768x432",
            "-framerate",
            "24",
            "-i",
        ])
        .arg(&frame)
        .args([
            "-frames:v",
            "104",
            "-c:v",
            "libopenh264",
            "-threads",
            "1",
            "-rc_mode",
            "bitrate",
            "-allow_skip_frames",
            "0",
            "-b:v",
            "1M",
            "-g",
            "24",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "iec61966-2-1",
            "-color_range",
            "tv",
            "-bsf:v",
            signal,
        ])
        .arg(&reel)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for i in 2..=7 {
        fs::copy(&reel, root.join(format!("{i:02}.mp4"))).unwrap();
    }
    let mut project = Project::new(Time(28 * TICKS_PER_SECOND)).unwrap();
    project
        .record("cue", Time(0), &[[100, -200], [25, -50]])
        .unwrap();
    let song = root.join("cue.daw");
    fs::write(&song, project.save().unwrap()).unwrap();
    Cut::new(&root, &song)
        .unwrap()
        .save(&root.join("initial"))
        .unwrap();
    root
}

fn weights(app: &mut App, count: usize) {
    app.step_and_render().unwrap();
    // Width 612 is divisible by 9. For the eight-frame fade the first
    // incoming sample occupies 68 pixels, and the ninth fills the whole row.
    for j in 0..9 {
        let y = 300 + j * 29;
        let split = 1070 - ((612 * (j + 1) + count.div_ceil(2)) / (count + 1)).min(612);
        for x in 458..1070 {
            let expected = if x < split {
                rgb(249, 190, 97)
            } else {
                rgb(106, 226, 183)
            };
            assert_eq!(
                app.framebuffer().pixels()[y * 1280 + x],
                expected,
                "pixel {x} {y}"
            );
        }
    }
}

fn check_copy(input: &Path, dir: &Path) {
    let initial = fs::read_to_string(input.join("cut.txt")).unwrap();
    assert!(initial.contains("shot 5 96 8 "));
    let edited = fs::read_to_string(dir.join("cut.txt")).unwrap();
    assert_eq!(edited, initial.replacen("shot 5 96 8 ", "shot 5 96 7 ", 1));
    for item in fs::read_dir(input).unwrap() {
        let item = item.unwrap();
        if item.file_name() != "cut.txt" {
            assert_eq!(
                fs::read(item.path()).unwrap(),
                fs::read(dir.join(item.file_name())).unwrap()
            );
        }
    }
}

#[test]
fn saved_cut_survives_reload_mode_changes_and_bad_inputs() {
    let root = project();
    let input = root.join("initial");
    let initial = fs::read(input.join("cut.txt")).unwrap();
    let copy = root.join("edited");
    let movie = root.join("refused.mov");
    let mut app = App::new_cpu_preview();
    // An invalid on-disk transition must fail before Studio opens a window.
    let impossible = root.join("invalid");
    Cut::open(&input).unwrap().save(&impossible).unwrap();
    for (from, to) in [
        ("shot 1 96 0 ", "shot 1 96 1 "),
        ("shot 6 96 8 ", "shot 6 96 9 "),
    ] {
        let broken = std::str::from_utf8(&initial).unwrap().replacen(from, to, 1);
        assert_ne!(broken.as_bytes(), initial.as_slice());
        fs::write(impossible.join("cut.txt"), broken).unwrap();
        assert!(Cut::open(&impossible).is_err());
    }
    app.select_studio(StudioId::Cad);
    assert!(app.open_cut(&input).is_err());
    app.select_studio(StudioId::Media);
    app.execute_mode_ui_action(A::MediaTogglePlay).unwrap();
    assert!(app.open_cut(&input).is_err());
    app.execute_mode_ui_action(A::MediaTogglePlay).unwrap();
    app.open_cut(&input).unwrap();
    assert!(app.open_cut(&impossible).is_err());
    assert!(
        app.execute_mode_ui_action(A::MediaAdjustDissolve(1))
            .is_err()
    );
    assert!(app.execute_mode_ui_action(A::MediaSelectShot(7)).is_err());
    assert!(app.execute_mode_ui_action(A::MediaTogglePlay).is_err());
    assert!(app.execute_mode_ui_action(A::AudioTogglePlay).is_err());
    assert!(app.run_active_preset().is_err());
    click(&mut app, 890, 688); // A covered Model shortcut cannot switch studios.
    click(&mut app, 788, 159);
    weights(&mut app, 8);
    click(&mut app, 145, 323);
    assert!(app.mode_status.contains("0 to 8"));
    click(&mut app, 82, 323);
    weights(&mut app, 7);
    assert!(app.handle_event(E::Undo).unwrap());
    weights(&mut app, 8);
    assert!(app.handle_event(E::Redo).unwrap());
    weights(&mut app, 7);
    app.execute_mode_ui_action(A::MediaAdjustDissolve(-7))
        .unwrap();
    weights(&mut app, 0);
    assert!(
        app.execute_mode_ui_action(A::MediaAdjustDissolve(-1))
            .is_err()
    );
    click(&mut app, 92, 366);
    weights(&mut app, 7);
    click(&mut app, 90, 538);
    assert!(app.mode_status.contains("unsaved"));
    assert!(app.open_cut(&input).is_err());
    assert!(app.save_cut(&input).is_err());
    assert!(app.render_cut(&movie).is_err());
    app.select_studio(StudioId::Audio);
    assert!(app.handle_event(E::Close).unwrap());
    app.step_and_render().unwrap();
    assert!(app.handle_event(E::TextEnter).unwrap());
    assert!(app.save_cut(&copy).is_err());
    assert!(app.render_cut(&movie).is_err());
    for action in [
        A::MediaNextClip,
        A::MediaTogglePlay,
        A::MediaSelectShot(2),
        A::MediaAdjustDissolve(-1),
        A::MediaOpenCut,
        A::MediaCloseCut,
        A::MediaRenderCut,
        A::MediaSaveCut,
        A::MediaCutUndo,
    ] {
        assert!(app.execute_mode_ui_action(action).is_err());
    }
    app.select_studio(StudioId::Media);
    weights(&mut app, 7);
    app.save_cut(&copy).unwrap();
    check_copy(&input, &copy);
    assert_eq!(fs::read(input.join("cut.txt")).unwrap(), initial);
    let bad = root.join("blocked");
    for name in ["05.mp4", "opening.title", "score.daw", "cut.txt"] {
        let file = copy.join(name);
        let bytes = fs::read(&file).unwrap();
        let mut changed = bytes.clone();
        *changed.last_mut().unwrap() ^= 1;
        fs::write(&file, changed).unwrap();
        assert!(app.save_cut(&bad).is_err());
        assert!(app.render_cut(&movie).is_err());
        assert!(app.open_cut(&copy).is_err());
        fs::write(&file, bytes).unwrap();
    }
    let manifest = copy.join("cut.txt");
    let edited = fs::read(&manifest).unwrap();
    fs::write(&manifest, &initial).unwrap();
    assert!(app.save_cut(&bad).unwrap_err().contains("changed on disk"));
    assert!(
        app.render_cut(&movie)
            .unwrap_err()
            .contains("changed on disk")
    );
    fs::write(&manifest, edited).unwrap();
    assert!(!bad.exists() && !movie.exists());
    fs::write(&movie, b"existing").unwrap();
    assert!(app.render_cut(&movie).is_err());
    assert_eq!(fs::read(&movie).unwrap(), b"existing");
    weights(&mut app, 7);
    click(&mut app, 90, 538);
    app.execute_mode_ui_action(A::MediaNextClip).unwrap();
    click(&mut app, 267, 320);
    click(&mut app, 788, 159);
    weights(&mut app, 7);
    let mut next = App::new_cpu_preview();
    next.select_studio(StudioId::Media);
    next.open_cut(&copy).unwrap();
    click(&mut next, 788, 159);
    weights(&mut next, 7);
    assert!(next.handle_event(E::SaveLevel).unwrap());
    let saved = next.mode_status.strip_prefix("Saved ").unwrap();
    check_copy(&input, Path::new(saved));
}

use daw::{
    decode_pcm16_wav,
    project::{Point, Project, Strip},
};
use desktop_studio::{
    DesktopStudioApp as App, modes_ui::ModeUiAction as A, studio_shell::StudioId,
    win32_host::HostEvent,
};
use std::{fs, path::Path, process::Command, time::SystemTime};
use timeline::time::Time;

#[test]
fn explicit_mix_command_and_reopen_control_are_discoverable() {
    let cli = env!("CARGO_BIN_EXE_broadsword-studio");
    let help = Command::new(cli).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8(help.stdout).unwrap().contains("--mix"));
    for args in [vec!["--mix"], vec!["--mix", "new.daw", "--play"]] {
        let invalid = Command::new(cli).args(args).output().unwrap();
        assert!(!invalid.status.success());
        assert!(String::from_utf8(invalid.stderr).unwrap().contains("--mix"));
    }
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    assert!(app.click_mode_ui(268, 320).unwrap());
    assert!(app.mode_status.contains("--mix"), "{}", app.mode_status);
}

fn click(app: &mut App, x: i32, y: i32) {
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

fn pcm(dir: &Path, name: &str) -> Vec<[i16; 2]> {
    let (rate, frames) = decode_pcm16_wav(&fs::read(dir.join(name)).unwrap()).unwrap();
    assert_eq!(rate, 48000);
    frames
}

#[test]
fn edits_survive_mode_changes_and_reopen_with_exact_direct_echo_and_mute() {
    let root = foundation::native::resolve_scratch_dir(None).join(format!(
        "audio mix {} {}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let input = root.join("input.daw");
    let wrong = root.join("other.daw");
    let at = |n| Time::from_samples(n, 48000).unwrap();
    let mut project = Project::new(at(6)).unwrap();
    for name in ["KCK", "SNR", "BAS"] {
        project.record(name, at(0), &[[10, -20]]).unwrap();
    }
    fs::write(&wrong, project.save().unwrap()).unwrap();
    project
        .record("LED", at(0), &[[800, -400], [200, 400]])
        .unwrap();
    project
        .set_strip(
            "LED",
            Strip {
                gain: vec![
                    Point {
                        tick: 0,
                        value: 0.5,
                    },
                    Point {
                        tick: at(1).0,
                        value: 1.0,
                    },
                ],
                send: vec![Point {
                    tick: 0,
                    value: 0.25,
                }],
                delay_samples: 2,
                feedback: 0.5,
                ..Strip::default()
            },
        )
        .unwrap();
    let bytes = project.save().unwrap();
    fs::write(&input, &bytes).unwrap();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Cad);
    assert!(app.open_mix(&input).is_err());
    app.select_studio(StudioId::Audio);
    app.open_mix(&input).unwrap();
    assert!(app.open_mix(&wrong).is_err());
    fs::write(&wrong, &bytes[..bytes.len() - 1]).unwrap();
    assert!(app.open_mix(&wrong).is_err());
    for action in [
        A::AudioTogglePlay,
        A::AudioToggleMute(4),
        A::AudioAdjustSelectedGain(f32::NAN),
        A::AudioAdjustSelectedGain(0.6),
    ] {
        assert!(app.execute_mode_ui_action(action).is_err());
    }
    for _ in 0..3 {
        click(&mut app, 92, 250);
    }
    click(&mut app, 149, 250);
    assert!(app.open_mix(&input).is_err());
    click(&mut app, 242, 410);
    assert!(app.mode_status.contains("unsaved"));
    app.select_studio(StudioId::Cad);
    assert!(app.handle_event(HostEvent::Close).unwrap());
    app.step_and_render().unwrap();
    assert!(app.handle_event(HostEvent::TextEnter).unwrap());
    for action in [
        A::AudioTogglePlay,
        A::AudioSelectNextTrack,
        A::AudioRenderMix,
        A::AudioToggleMute(3),
    ] {
        assert!(app.execute_mode_ui_action(action).is_err());
    }
    let edited = root.join("edited");
    assert!(app.render_mix(&edited).is_err());
    app.select_studio(StudioId::Audio);
    app.render_mix(&edited).unwrap();
    let expected = [
        [340, -170],
        [170, 340],
        [200, -100],
        [50, 100],
        [100, -50],
        [25, 50],
    ];
    assert_eq!(pcm(&edited, "LED.wav"), expected);
    assert_eq!(
        pcm(&edited, "master.wav"),
        [
            [370, -230],
            [170, 340],
            [200, -100],
            [50, 100],
            [100, -50],
            [25, 50]
        ]
    );
    click(&mut app, 66, 332);
    assert!(app.render_mix(&edited).is_err());
    assert!(app.execute_mode_ui_action(A::AudioCloseMix).is_err());
    let muted = root.join("muted");
    app.render_mix(&muted).unwrap();
    assert_eq!(pcm(&muted, "LED.wav"), [[0, 0]; 6]);
    assert_eq!(
        pcm(&muted, "master.wav"),
        [[30, -60], [0, 0], [0, 0], [0, 0], [0, 0], [0, 0]]
    );
    click(&mut app, 242, 410);
    click(&mut app, 268, 320);
    click(&mut app, 66, 332);
    let restored = root.join("restored");
    app.render_mix(&restored).unwrap();
    assert_eq!(pcm(&restored, "LED.wav"), expected);
    for name in [
        "mix.daw",
        "master.wav",
        "LED.wav",
        "KCK.wav",
        "BAS.wav",
        "SNR.wav",
    ] {
        assert_eq!(
            fs::read(edited.join(name)).unwrap(),
            fs::read(restored.join(name)).unwrap()
        );
    }
    assert_eq!(fs::read(input).unwrap(), bytes);
}

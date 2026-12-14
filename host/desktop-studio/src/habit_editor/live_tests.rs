use super::*;
use crate::modes_ui::ModeUiAction;
use std::time::{Duration, Instant};
use window_input::desktop::DesktopEvent;

fn down(vk: usize) -> DesktopEvent {
    DesktopEvent::KeyDown {
        vk,
        is_repeat: false,
        ctrl: false,
        shift: false,
        t0_us: 0,
    }
}

fn at(start: Instant, n: u64, hz: u64) -> Instant {
    start + Duration::from_nanos((n * 1_000_000_000).div_ceil(hz))
}

fn setup() -> (DesktopStudioApp, PathBuf, Vec<i16>) {
    let dir = foundation::native::resolve_scratch_dir(None).join(format!(
        "habit-live-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let samples: Vec<i16> = (0..997i16).flat_map(|v| [200 + v, -1400 - v]).collect();
    fs::write(
        dir.join("master.wav"),
        mediaio::encode_pcm16_stereo_wav_bytes(44100, &samples),
    )
    .unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.execute_mode_ui_action(ModeUiAction::ImageApplyProcGraph)
        .unwrap();
    app.open_trail_folder(&dir).unwrap();
    for op in [
        A::Place(0, 10),
        A::Select(Tool::Crystal),
        A::Place(0, 0),
        A::Save,
        A::Play,
    ] {
        app.execute_mode_ui_action(ModeUiAction::Habit(op)).unwrap();
    }
    let e = app.habit.as_mut().unwrap();
    e.load_music();
    assert!(e.live.status().contains("Paused"));
    (app, dir, samples)
}

#[test]
fn held_movement_and_looped_stereo_match_direct_replay_at_two_refresh_rates() {
    for hz in [24, 144] {
        let (mut app, dir, samples) = setup();
        let e = app.habit.as_mut().unwrap();
        let start = Instant::now();
        assert!(e.live.capture(down(0x57)));
        let mut out = Vec::new();
        for n in 0..=hz {
            let now = at(start, n, hz);
            e.advance(now, true, None).unwrap();
            e.live.submit(now, |pcm| {
                out.extend_from_slice(pcm);
                true
            });
            assert_eq!(
                e.recording.ticks,
                (60 * n / hz).min(43) as usize,
                "refresh {hz} at {n}"
            );
        }
        assert_eq!(out.len(), 43 * 735 * 2);
        let pos = e.playing.as_ref().unwrap().game().player_pos;
        let live = e.run().unwrap().to_owned();
        for op in [A::Play, A::Save, A::Open] {
            app.execute_mode_ui_action(ModeUiAction::Habit(op)).unwrap();
        }
        let saved = fs::read_to_string(dir.join("trail-002/run.txt")).unwrap();
        assert_eq!(saved, live);
        let inputs = HabitProject::replay_inputs(&saved).unwrap();
        assert_eq!(
            inputs,
            vec![
                InputState {
                    forward: true,
                    ..Default::default()
                };
                43
            ]
        );
        let project = HabitProject::from_text(
            &fs::read_to_string(dir.join("trail-002/level.habit")).unwrap(),
        )
        .unwrap();
        let mut direct = project.start_pie(&mut app.workspace.context.doc).unwrap();
        let mut i = 0;
        for input in inputs {
            direct.step(&input);
            for effect in direct.game().audio.mix_pcm16_block(44100, 735) {
                assert_eq!(
                    out[i],
                    effect.saturating_add(samples[i % samples.len()]),
                    "sample {i} at {hz} Hz"
                );
                i += 1;
            }
        }
        assert_eq!(pos, direct.game().player_pos);
        assert_eq!(direct.game().score(), 1);
        println!(
            "{hz} Hz: finish at tick 43 {pos:?}, {} stereo frames match",
            i / 2
        );
    }
}

#[test]
fn portable_recording_preserves_idle_jump_and_camera_keys() {
    let mut run = Recording::default();
    let jump = InputState {
        jump: true,
        cam_left: true,
        ..InputState::default()
    };
    let right = InputState {
        cam_right: true,
        forward: true,
        ..InputState::default()
    };
    run.append(InputState::default(), 2);
    run.append(jump, 1);
    run.append(right, 1);
    assert_eq!(
        HabitProject::replay_inputs(&run.script).expect("idle is valid during live play"),
        [InputState::default(), InputState::default(), jump, right]
    );
}

#[test]
fn step_button_advances_with_the_mix_even_before_the_first_window_update() {
    let (mut app, _, _) = setup();
    let start = Instant::now();
    // Stop and immediately restart to exercise a Play and Step click in
    // the same pump, before the audio master or clock has been initialized.
    for (x, y) in [(80, 500), (80, 500), (80, 565)] {
        app.handle_event(HostEvent::Click { x, y }).unwrap();
        app.handle_event(HostEvent::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        })
        .unwrap();
        app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    }
    let e = app.habit.as_mut().unwrap();
    e.load_music();
    assert_eq!(e.recording.ticks, 0, "step bypassed the live clock");
    e.advance(start, true, None).unwrap();
    let now = at(start, 10, 60);
    e.advance(now, true, None).unwrap();
    let mut frames = 0;
    e.live.submit(now, |pcm| {
        frames = pcm.len() / 2;
        true
    });
    assert_eq!(frames, 7350);
    assert_eq!(
        HabitProject::replay_inputs(&e.recording.script).unwrap(),
        vec![
            InputState {
                forward: true,
                ..Default::default()
            };
            10
        ]
    );
    e.advance(at(start, 11, 60), true, None).unwrap();
    assert!(e.recording.script.ends_with("1 -\n"));
}

#[test]
fn a_short_tap_survives_one_tick_and_keyboard_repeat_cannot_restart_play() {
    let mut live = live::Playback::default();
    let repeat = |vk| DesktopEvent::KeyDown {
        vk,
        is_repeat: true,
        ctrl: false,
        shift: false,
        t0_us: 12,
    };
    assert!(!live.capture(down(0x50)));
    assert!(live.capture(repeat(0x50)));
    assert!(live.capture(down(0x20)));
    live.capture(DesktopEvent::KeyUp { vk: 0x20 });
    assert!(live.controls.tick().jump);
    live.capture(repeat(0x20));
    assert_eq!(live.controls.tick(), InputState::default());
    live.capture(down(0x58));
    live.capture(down(0x53));
    assert!(live.controls.tick().backward);
    live.capture(DesktopEvent::KeyUp { vk: 0x58 });
    assert!(live.controls.tick().backward);
    live.capture(DesktopEvent::KeyUp { vk: 0x53 });
    assert_eq!(live.controls.tick(), InputState::default());
}

#[test]
fn releases_focus_loss_and_pad_disconnect_do_not_latch_movement() {
    let (mut app, _, _) = setup();
    let e = app.habit.as_mut().unwrap();
    let start = Instant::now();
    let frame = |e: &mut Editor, n, pad| e.advance(at(start, n, 60), true, pad).unwrap();
    frame(e, 0, Some(0));
    assert!(e.live.capture(down(0x57)));
    frame(e, 1, Some(0));
    e.live.capture(DesktopEvent::KeyUp { vk: 0x57 });
    frame(e, 2, Some(0));
    // An XInput D-pad right. A reconnect with the stick held is not a new press.
    frame(e, 3, Some(8));
    frame(e, 4, None);
    frame(e, 5, Some(8));
    frame(e, 6, Some(0));
    frame(e, 7, Some(8));
    assert!(e.live.capture(down(0x41)));
    e.live.capture(DesktopEvent::KillFocus);
    e.advance(at(start, 80, 60), false, Some(8)).unwrap();
    frame(e, 100, Some(8));
    frame(e, 101, Some(8));
    // Paused for a stall. Never simulate the missing seconds on return.
    e.live.capture(down(0x57));
    frame(e, 150, None);
    frame(e, 151, None);
    frame(e, 152, None);
    let empty = InputState::default();
    let w = InputState {
        forward: true,
        ..empty
    };
    let d = InputState {
        right: true,
        ..empty
    };
    let inputs = HabitProject::replay_inputs(&e.recording.script).unwrap();
    assert_eq!(inputs, [w, empty, d, empty, empty, empty, d, empty, empty]);
    let game = e.playing.as_ref().unwrap().game();
    assert!(game.player_pos[0] > 0.0 && game.player_pos[2] < 10.);
}

#[test]
fn mute_and_failed_output_do_not_rewind_or_queue_stale_audio() {
    let (mut app, _, _) = setup();
    let e = app.habit.as_mut().unwrap();
    let start = Instant::now();
    let mut submitted = Vec::new();
    for n in 0..=65 {
        let now = at(start, n, 60);
        if n == 2 || n == 4 {
            assert!(e.live.capture(down(0x4d)));
            e.live.capture(DesktopEvent::KeyUp { vk: 0x4d });
        }
        e.advance(now, true, None).unwrap();
        e.live.submit(now, |pcm| {
            assert_eq!(pcm.len(), 1470);
            submitted.push(n);
            // Simulate a device rejection at the fourth audio block.
            n != 4
        });
        if n == 2 || n == 3 {
            assert!(e.live.status().contains("Muted"));
        }
        if n == 4 || n == 63 {
            assert!(e.live.status().contains("unavailable"));
        }
    }
    assert_eq!(submitted, [1, 4, 64, 65]);
    assert_eq!(e.recording.ticks, 65);
    assert!(e.live.status().contains("Music + effects"));
    let mut latest = Vec::new();
    let now = at(start, 66, 60);
    e.advance(now, true, None).unwrap();
    e.live.submit(now, |pcm| {
        latest.extend_from_slice(pcm);
        true
    });
    let game = e.playing.as_ref().unwrap().game();
    let sfx = game.audio.mix_pcm16_block(44100, 735);
    let offset = (65 * 735 % 997) as i16;
    assert_eq!(latest[0], sfx[0].saturating_add(200 + offset));
    assert_eq!(latest[1], sfx[1].saturating_add(-1400 - offset));
}

// Send keyboard messages synchronously to our own hidden, non-activating
// window. Do not inject global input or open an audio device in this test.
#[cfg(windows)]
#[test]
fn desktop_messages_are_consumed_once_and_cancelled_when_unfocused() {
    use crate::win32_host::{Placement, Win32Window};
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendMessageW(hwnd: isize, msg: u32, w: usize, l: isize) -> isize;
    }
    let (mut app, _, _) = setup();
    let mut window = Win32Window::open("Habit input", 1280, 720, Placement::OffScreen).unwrap();
    let hwnd = window.hwnd();
    let send = |event, vk| {
        // SAFETY: hwnd belongs to this thread's live window, and WM_KEYDOWN,
        // WM_KEYUP and WM_KILLFOCUS all take integer arguments here.
        unsafe {
            SendMessageW(hwnd, event, vk, 0);
        }
    };
    let start = Instant::now();
    app.trail_events(&mut window);
    app.habit
        .as_mut()
        .unwrap()
        .advance(start, true, None)
        .unwrap();
    for (n, (event, key)) in [(0x100, 0x57), (0x101, 0x57), (0x100, 0x44), (8, 0)]
        .into_iter()
        .enumerate()
    {
        send(event, key);
        let events = app.trail_events(&mut window);
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, HostEvent::PlaytestMove { .. }))
        );
        let e = app.habit.as_mut().unwrap();
        e.advance(at(start, n as u64 + 1, 60), true, None).unwrap();
    }
    let e = app.habit.as_mut().unwrap();
    e.advance(at(start, 5, 60), true, None).unwrap();
    let inputs = HabitProject::replay_inputs(&e.recording.script).unwrap();
    let idle = InputState::default();
    assert_eq!(
        inputs,
        [
            InputState {
                forward: true,
                ..idle
            },
            idle,
            InputState {
                right: true,
                ..idle
            },
            idle
        ]
    );
    app.monitor_trail(&window, &mut None);
    assert_eq!(app.habit.as_ref().unwrap().live.status(), "Paused");
    app.execute_mode_ui_action(ModeUiAction::Habit(A::Play))
        .unwrap();
    send(0x100, 0x50);
    send(0x100, 0x57);
    for ev in app.trail_events(&mut window) {
        app.handle_event(ev).unwrap();
    }
    let e = app.habit.as_mut().unwrap();
    e.advance(start, true, None).unwrap();
    e.advance(at(start, 1, 60), true, None).unwrap();
    assert_eq!(e.recording.script, "1 W\n");
    app.step_and_render().unwrap();
    window.present(app.framebuffer()).unwrap();
}

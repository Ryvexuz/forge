//! The renderer can poll several times between fixed ticks, or catch up after
//! a long frame. Replay identical controls through the OS and headless pumps.
use game_runtime::{
    play::{FIXED_DT, PlayableGame, builtin_campaign_levels},
    win32_game::{GAMEPAD_LOOK_SENSITIVITY, InputState, Placement, Win32GameWindow},
};
use window_input::{
    desktop::DesktopEvent as Event,
    events::{GamepadAxis, GamepadButton, MouseButton},
};

fn down(key: u8, is_repeat: bool) -> Event {
    Event::KeyDown {
        vk: usize::from(key),
        is_repeat,
        ctrl: false,
        shift: false,
        t0_us: 0,
    }
}

fn up(key: u8) -> Event {
    Event::KeyUp {
        vk: usize::from(key),
    }
}

fn pad(button: GamepadButton, down: bool) -> Event {
    Event::GamepadButton {
        gamepad: 1,
        button,
        down,
        t0_us: 0,
    }
}

fn drag(x: i32, y: i32) -> Event {
    Event::MouseMove {
        x,
        y,
        lbutton: true,
        rbutton: false,
        mbutton: false,
        shift: false,
        t0_us: 0,
    }
}

fn press_mouse() -> Event {
    Event::MouseButton {
        button: MouseButton::Left,
        down: true,
        x: 10,
        y: 20,
        shift: false,
        t0_us: 0,
    }
}

fn frame(
    win: &mut Win32GameWindow,
    events: impl IntoIterator<Item = Event>,
    ticks: usize,
) -> Vec<InputState> {
    for event in events {
        win.handle_event(event);
    }
    assert!(win.poll_events());
    (0..ticks).map(|_| win.take_tick_input()).collect()
}

fn replay(win: &mut Win32GameWindow) {
    let mut game = PlayableGame::from_campaign(builtin_campaign_levels(), false);
    assert!(game.campaign_levels.len() >= 2);
    assert!(win.poll_events());
    assert_eq!(game.campaign_index, 0);
    assert!(!game.audio_muted);

    // Down and up can both land before the first step. Polling and
    // presenting alone must never acknowledge the tap or drag distance.
    assert!(
        frame(
            win,
            [
                down(b'M', false),
                down(b'W', false),
                press_mouse(),
                drag(13, 18)
            ],
            0
        )
        .is_empty()
    );
    frame(win, [down(b'M', true), up(b'M'), drag(17, 23)], 0);
    for _ in 0..5 {
        frame(win, [], 0);
        win.present_bgra(&[0; 64 * 48 * 4], 64, 48).unwrap();
    }
    let one = frame(win, [], 1)[0];
    assert!(one.forward && one.mute_toggled);
    assert!((one.mouse_dx - 7. * 0.006).abs() < 1e-6);
    assert!((one.mouse_dy - 3. * 0.006).abs() < 1e-6);
    game.step(&one, FIXED_DT);
    assert!(game.audio_muted);
    let before = game.player_pos;

    // The mouse moves once, while the held analog stick applies each tick.
    frame(
        win,
        [
            drag(19, 23),
            Event::GamepadAxis {
                gamepad: 1,
                axis: GamepadAxis::RightX,
                value: i16::MAX,
                normalized: 1.,
                t0_us: 0,
            },
            pad(GamepadButton::West, true),
        ],
        0,
    );
    let held = frame(win, [], 6);
    for (i, state) in held.iter().enumerate() {
        assert!(state.forward && state.sprint && !state.mute_toggled);
        let extra = if i == 0 { 2. * 0.006 } else { 0. };
        assert!((state.mouse_dx - GAMEPAD_LOOK_SENSITIVITY - extra).abs() < 1e-6);
        assert_eq!(state.mouse_dy, 0.);
        game.step(state, FIXED_DT);
    }
    assert_ne!(game.player_pos, before);
    assert!(game.audio_muted);

    frame(win, [Event::KillFocus, down(b'R', false)], 0);
    let reset = frame(win, [down(b'R', true), down(b'R', false)], 4);
    for (i, state) in reset.iter().enumerate() {
        assert_eq!(
            *state,
            InputState {
                reset_pressed: i == 0,
                ..InputState::default()
            }
        );
        game.step(state, FIXED_DT);
    }
    assert!((game.elapsed_secs - 3. * FIXED_DT).abs() < 1e-6);

    frame(win, [up(b'R'), pad(GamepadButton::East, true)], 0);
    let next = frame(win, [pad(GamepadButton::East, true)], 6);
    for (i, state) in next.iter().enumerate() {
        assert_eq!(
            *state,
            InputState {
                next_level_pressed: i == 0,
                ..InputState::default()
            }
        );
        game.step(state, FIXED_DT);
        assert_eq!(game.campaign_index, 1);
    }
    assert!((game.elapsed_secs - 5. * FIXED_DT).abs() < 1e-6);

    // Two distinct taps while paused require two deliveries. Holding or
    // auto-repeating either button must not generate another one.
    frame(win, [down(b'M', false), up(b'M')], 0);
    frame(
        win,
        [
            pad(GamepadButton::Back, true),
            pad(GamepadButton::Back, true),
        ],
        0,
    );
    let taps = frame(win, [], 5);
    for (i, state) in taps.iter().enumerate() {
        assert_eq!(
            *state,
            InputState {
                mute_toggled: i < 2,
                ..InputState::default()
            }
        );
        game.step(state, FIXED_DT);
        assert_eq!(game.audio_muted, i != 0);
    }

    frame(
        win,
        [
            down(b'N', false),
            down(b'R', false),
            down(b'W', false),
            down(b'M', false),
            press_mouse(),
            drag(300, 200),
            pad(GamepadButton::South, true),
        ],
        0,
    );
    assert_eq!(
        frame(win, [Event::KillFocus], 2),
        [InputState::default(); 2]
    );
    assert_eq!(
        frame(win, [pad(GamepadButton::East, true)], 1)[0],
        InputState {
            next_level_pressed: true,
            ..InputState::default()
        }
    );
    win.handle_event(Event::Close);
    assert!(!win.poll_events());
    assert!(win.take_tick_input().close_requested);
}

#[test]
fn headless_fixed_tick_replay() {
    replay(&mut Win32GameWindow::open("Fixed ticks", 64, 48, Placement::Headless).unwrap());
}

#[cfg(target_os = "linux")]
#[test]
fn sdl_fixed_tick_replay() {
    if std::env::var_os("FORGE_TICK_EDGES_CHILD").is_none() {
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sdl_fixed_tick_replay", "--nocapture"])
            .env("SDL_VIDEO_DRIVER", "dummy")
            .env("SDL_VIDEODRIVER", "dummy")
            .env("FORGE_TICK_EDGES_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(String::from_utf8_lossy(&run.stdout).contains("1 passed"));
        return;
    }
    let mut win = Win32GameWindow::open("Fixed ticks", 64, 48, Placement::Normal).unwrap();
    assert_eq!(win.backend_name(), "dummy");
    replay(&mut win);
}

#[cfg(windows)]
#[test]
fn win32_fixed_tick_replay() {
    replay(&mut Win32GameWindow::open("Fixed ticks", 64, 48, Placement::OffScreen).unwrap());
}

#[test]
fn one_pump_per_tick_clients_preserve_their_sampling_contract() {
    let mut win = Win32GameWindow::open("Single tick", 64, 48, Placement::Headless).unwrap();
    let both = win.pump_with_events([down(b'N', false), down(b'R', false), down(b'M', false)]);
    assert!(both.next_level_pressed && both.reset_pressed && both.mute_toggled);
    assert_eq!(win.pump(), InputState::default());
    win.handle_event(down(0x1b, false));
    assert!(!win.poll_events());
}

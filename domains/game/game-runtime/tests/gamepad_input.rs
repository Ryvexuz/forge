//! Real unit & integration tests for gamepad axis normalization and gamepad input
//! consumption in `game_runtime::win32_game`.

use game_runtime::play::{FIXED_DT, PlayableGame};
use game_runtime::win32_game::{
    GAMEPAD_LOOK_SENSITIVITY, GAMEPAD_STICK_DEADZONE, GAMEPAD_TRIGGER_DEADZONE, InputState,
    Placement, Win32GameWindow, apply_radial_stick_deadzone, apply_stick_deadzone,
    apply_trigger_deadzone, normalize_gamepad_axis, normalize_gamepad_stick,
    normalize_gamepad_trigger,
};
use window_input::desktop::DesktopEvent;
use window_input::events::{GamepadAxis, GamepadButton, MouseButton};

fn axis_ev(axis: GamepadAxis, value: i16) -> DesktopEvent {
    DesktopEvent::GamepadAxis {
        gamepad: 1,
        axis,
        value,
        normalized: axis.normalize(value),
        t0_us: 100,
    }
}

fn btn_ev(button: GamepadButton, down: bool) -> DesktopEvent {
    DesktopEvent::GamepadButton {
        gamepad: 1,
        button,
        down,
        t0_us: 100,
    }
}

fn headless_window() -> Win32GameWindow {
    Win32GameWindow::open("GamepadTest", 320, 240, Placement::Headless)
        .expect("headless game window opens")
}

#[test]
fn stick_normalization_bounds_deadzone_and_rescaling() {
    // Extremes and center
    assert_eq!(
        normalize_gamepad_stick(i16::MIN, GAMEPAD_STICK_DEADZONE),
        -1.0
    );
    assert_eq!(normalize_gamepad_stick(0, GAMEPAD_STICK_DEADZONE), 0.0);
    assert_eq!(
        normalize_gamepad_stick(i16::MAX, GAMEPAD_STICK_DEADZONE),
        1.0
    );

    // Deadzone suppression: <= 0.20 raw normalized (6553 / 32767 = 0.19998...)
    assert_eq!(normalize_gamepad_stick(6553, GAMEPAD_STICK_DEADZONE), 0.0);
    assert_eq!(normalize_gamepad_stick(-6553, GAMEPAD_STICK_DEADZONE), 0.0);
    assert_eq!(normalize_gamepad_stick(3000, GAMEPAD_STICK_DEADZONE), 0.0);
    assert_eq!(normalize_gamepad_stick(-3000, GAMEPAD_STICK_DEADZONE), 0.0);

    // Just outside deadzone produces small non-zero output of the right sign
    let pos_small = normalize_gamepad_stick(7000, GAMEPAD_STICK_DEADZONE);
    let neg_small = normalize_gamepad_stick(-7000, GAMEPAD_STICK_DEADZONE);
    assert!(pos_small > 0.0 && pos_small < 0.05, "got {pos_small}");
    assert!(neg_small < 0.0 && neg_small > -0.05, "got {neg_small}");

    // Rescaling accuracy: raw 0.60 with 0.20 deadzone -> (0.60 - 0.20) / 0.80 = 0.50
    let mid_pos = apply_stick_deadzone(0.60, 0.20);
    let mid_neg = apply_stick_deadzone(-0.60, 0.20);
    assert!((mid_pos - 0.50).abs() < 1e-6, "got {mid_pos}");
    assert!((mid_neg + 0.50).abs() < 1e-6, "got {mid_neg}");

    // Non-finite and out-of-range sanitization
    assert_eq!(apply_stick_deadzone(f32::NAN, 0.20), 0.0);
    assert_eq!(apply_stick_deadzone(f32::INFINITY, 0.20), 0.0);
    assert_eq!(apply_stick_deadzone(2.5, 0.20), 1.0);
    assert_eq!(apply_stick_deadzone(-2.5, 0.20), -1.0);

    // Monotonicity across full i16 sweep
    let mut prev = -1.0_f32;
    for raw in (i16::MIN..=i16::MAX).step_by(257) {
        let cur = normalize_gamepad_stick(raw, GAMEPAD_STICK_DEADZONE);
        assert!(
            (-1.0..=1.0).contains(&cur),
            "out of bounds at raw={raw}: {cur}"
        );
        assert!(
            cur >= prev - 1e-6,
            "non-monotonic at raw={raw}: prev={prev} cur={cur}"
        );
        prev = cur;
    }
}

#[test]
fn radial_stick_deadzone_clamps_diagonal_and_sanitizes() {
    assert_eq!(apply_radial_stick_deadzone(0.10, 0.10, 0.20), (0.0, 0.0));

    let (dx, dy) = apply_radial_stick_deadzone(1.0, 1.0, 0.20);
    let mag = dx.hypot(dy);
    assert!(
        (mag - 1.0).abs() < 1e-5,
        "diagonal should clamp to unit circle, got mag={mag}"
    );
    assert!((dx - dy).abs() < 1e-6);

    let (sx, sy) = apply_radial_stick_deadzone(0.60, 0.0, 0.20);
    assert!((sx - 0.50).abs() < 1e-6);
    assert_eq!(sy, 0.0);

    assert_eq!(
        apply_radial_stick_deadzone(f32::NAN, f32::NEG_INFINITY, 0.20),
        (0.0, 0.0)
    );
}

#[test]
fn trigger_normalization_and_axis_dispatch() {
    assert_eq!(
        normalize_gamepad_trigger(i16::MIN, GAMEPAD_TRIGGER_DEADZONE),
        0.0
    );
    assert_eq!(normalize_gamepad_trigger(-1, GAMEPAD_TRIGGER_DEADZONE), 0.0);
    assert_eq!(normalize_gamepad_trigger(0, GAMEPAD_TRIGGER_DEADZONE), 0.0);
    // Inside 0.15 deadzone: 4915 / 32767 = 0.149998...
    assert_eq!(
        normalize_gamepad_trigger(4915, GAMEPAD_TRIGGER_DEADZONE),
        0.0
    );
    assert_eq!(
        normalize_gamepad_trigger(i16::MAX, GAMEPAD_TRIGGER_DEADZONE),
        1.0
    );

    // Midpoint above 0.15 deadzone: 0.575 -> (0.575 - 0.15) / 0.85 = 0.50
    let half = apply_trigger_deadzone(0.575, 0.15);
    assert!((half - 0.50).abs() < 1e-6, "got {half}");
    assert_eq!(apply_trigger_deadzone(f32::NAN, 0.15), 0.0);

    // Axis dispatch distinguishes triggers from sticks
    assert_eq!(
        normalize_gamepad_axis(GamepadAxis::LeftTrigger, i16::MIN),
        0.0
    );
    assert_eq!(
        normalize_gamepad_axis(GamepadAxis::RightTrigger, i16::MAX),
        1.0
    );
    assert_eq!(normalize_gamepad_axis(GamepadAxis::LeftX, i16::MIN), -1.0);
    assert_eq!(normalize_gamepad_axis(GamepadAxis::RightY, i16::MAX), 1.0);
}

#[test]
fn gamepad_left_stick_and_dpad_drive_movement_with_deadzone() {
    let mut win = headless_window();

    // Small drift inside deadzone must not move the player.
    let state = win.pump_with_events([
        axis_ev(GamepadAxis::LeftX, 5000),
        axis_ev(GamepadAxis::LeftY, -5000),
    ]);
    assert_eq!(state, InputState::default());

    // Push forward-right (negative Y = forward, positive X = right).
    let state = win.pump_with_events([
        axis_ev(GamepadAxis::LeftX, 20_000),
        axis_ev(GamepadAxis::LeftY, -25_000),
    ]);
    assert!(state.forward);
    assert!(!state.backward);
    assert!(state.right);
    assert!(!state.left);

    // Slight Y drift while pushing pure left must not trigger forward/backward.
    let state = win.pump_with_events([
        axis_ev(GamepadAxis::LeftX, i16::MIN),
        axis_ev(GamepadAxis::LeftY, 2000),
    ]);
    assert!(state.left);
    assert!(!state.right);
    assert!(!state.forward);
    assert!(!state.backward);

    // Recenter stick -> idle.
    let state = win.pump_with_events([
        axis_ev(GamepadAxis::LeftX, 0),
        axis_ev(GamepadAxis::LeftY, 0),
    ]);
    assert_eq!(state, InputState::default());

    // D-pad press & release
    let state = win.pump_with_events([
        btn_ev(GamepadButton::DPadDown, true),
        btn_ev(GamepadButton::DPadLeft, true),
    ]);
    assert!(state.backward);
    assert!(state.left);
    assert!(!state.forward);
    assert!(!state.right);

    let state = win.pump_with_events([
        btn_ev(GamepadButton::DPadDown, false),
        btn_ev(GamepadButton::DPadLeft, false),
    ]);
    assert_eq!(state, InputState::default());
}

#[test]
fn gamepad_jump_sprint_triggers_and_camera_look() {
    let mut win = headless_window();

    // Jump (South) and sprint (West) are held across frames until released.
    let s1 = win.pump_with_events([
        btn_ev(GamepadButton::South, true),
        btn_ev(GamepadButton::West, true),
    ]);
    assert!(s1.jump);
    assert!(s1.sprint);

    // Still held on next pump with no new events.
    let s2 = win.pump_with_events([]);
    assert!(s2.jump);
    assert!(s2.sprint);

    // Release face buttons, test triggers & L3 for sprint.
    let s3 = win.pump_with_events([
        btn_ev(GamepadButton::South, false),
        btn_ev(GamepadButton::West, false),
        axis_ev(GamepadAxis::RightTrigger, 3000), // inside trigger deadzone
    ]);
    assert!(!s3.jump);
    assert!(!s3.sprint);

    let s4 = win.pump_with_events([axis_ev(GamepadAxis::RightTrigger, 20_000)]);
    assert!(s4.sprint);

    let s5 = win.pump_with_events([
        axis_ev(GamepadAxis::RightTrigger, 0),
        axis_ev(GamepadAxis::LeftTrigger, 20_000),
    ]);
    assert!(s5.sprint);

    let s6 = win.pump_with_events([
        axis_ev(GamepadAxis::LeftTrigger, 0),
        btn_ev(GamepadButton::LeftStick, true),
    ]);
    assert!(s6.sprint);

    let s7 = win.pump_with_events([btn_ev(GamepadButton::LeftStick, false)]);
    assert!(!s7.sprint);

    // Camera look: right stick inside deadzone produces zero delta.
    let look0 = win.pump_with_events([
        axis_ev(GamepadAxis::RightX, 4000),
        axis_ev(GamepadAxis::RightY, -4000),
    ]);
    assert_eq!(look0.mouse_dx, 0.0);
    assert_eq!(look0.mouse_dy, 0.0);

    // Full right-stick deflection produces scaled look delta every frame while held.
    let look1 = win.pump_with_events([
        axis_ev(GamepadAxis::RightX, i16::MAX),
        axis_ev(GamepadAxis::RightY, 0),
    ]);
    assert!((look1.mouse_dx - GAMEPAD_LOOK_SENSITIVITY).abs() < 1e-6);
    assert_eq!(look1.mouse_dy, 0.0);

    let look2 = win.pump_with_events([]);
    assert!((look2.mouse_dx - GAMEPAD_LOOK_SENSITIVITY).abs() < 1e-6);

    // Negative Y tilts pitch opposite direction; shoulders drive cam_left/cam_right.
    let look3 = win.pump_with_events([
        axis_ev(GamepadAxis::RightX, 0),
        axis_ev(GamepadAxis::RightY, i16::MIN),
        btn_ev(GamepadButton::LeftShoulder, true),
        btn_ev(GamepadButton::RightShoulder, true),
    ]);
    assert_eq!(look3.mouse_dx, 0.0);
    assert!((look3.mouse_dy + GAMEPAD_LOOK_SENSITIVITY).abs() < 1e-6);
    assert!(look3.cam_left);
    assert!(look3.cam_right);
}

#[test]
fn gamepad_edge_triggered_actions_and_close_request() {
    let mut win = headless_window();

    // First press triggers reset, next_level, and mute edges once.
    let s1 = win.pump_with_events([
        btn_ev(GamepadButton::North, true),
        btn_ev(GamepadButton::East, true),
        btn_ev(GamepadButton::Back, true),
    ]);
    assert!(s1.reset_pressed);
    assert!(s1.next_level_pressed);
    assert!(s1.mute_toggled);
    assert!(!s1.close_requested);

    // Holding (including duplicate down=true events) must NOT re-trigger edges.
    let s2 = win.pump_with_events([
        btn_ev(GamepadButton::North, true),
        btn_ev(GamepadButton::East, true),
        btn_ev(GamepadButton::Back, true),
    ]);
    assert!(!s2.reset_pressed);
    assert!(!s2.next_level_pressed);
    assert!(!s2.mute_toggled);

    // Releasing does not trigger edges.
    let s3 = win.pump_with_events([
        btn_ev(GamepadButton::North, false),
        btn_ev(GamepadButton::East, false),
        btn_ev(GamepadButton::Back, false),
    ]);
    assert!(!s3.reset_pressed);
    assert!(!s3.next_level_pressed);
    assert!(!s3.mute_toggled);

    // Pressing again fires edges once more, and RightStick also toggles mute.
    let s4 = win.pump_with_events([
        btn_ev(GamepadButton::North, true),
        btn_ev(GamepadButton::RightStick, true),
    ]);
    assert!(s4.reset_pressed);
    assert!(!s4.next_level_pressed);
    assert!(s4.mute_toggled);

    // Start requests close just like Escape.
    assert!(win.is_open());
    let s5 = win.pump_with_events([btn_ev(GamepadButton::Start, true)]);
    assert!(s5.close_requested);
    assert!(!win.is_open());

    // Guide also requests close on a fresh window.
    let mut win2 = headless_window();
    let s6 = win2.pump_with_events([btn_ev(GamepadButton::Guide, true)]);
    assert!(s6.close_requested);
    assert!(!win2.is_open());
}

#[test]
fn kill_focus_clears_both_keyboard_and_gamepad_state() {
    let mut win = headless_window();

    let active = win.pump_with_events([
        DesktopEvent::KeyDown {
            vk: 0x57, // W
            is_repeat: false,
            ctrl: false,
            shift: false,
            t0_us: 10,
        },
        axis_ev(GamepadAxis::LeftX, i16::MAX),
        axis_ev(GamepadAxis::RightY, i16::MIN),
        axis_ev(GamepadAxis::RightTrigger, i16::MAX),
        btn_ev(GamepadButton::South, true),
        btn_ev(GamepadButton::LeftShoulder, true),
        btn_ev(GamepadButton::DPadUp, true),
    ]);
    assert!(active.forward);
    assert!(active.right);
    assert!(active.jump);
    assert!(active.sprint);
    assert!(active.cam_left);
    assert!(active.mouse_dy < 0.0);

    // Focus loss wipes all held keys, buttons, sticks, and triggers.
    let cleared = win.pump_with_events([DesktopEvent::KillFocus]);
    assert_eq!(cleared, InputState::default());

    // Subsequent pump remains clean.
    let after = win.pump_with_events([]);
    assert_eq!(after, InputState::default());
}

#[test]
fn keyboard_mouse_and_gamepad_coexist_without_clobbering() {
    let mut win = headless_window();

    // Hold W (keyboard) + DPadUp (gamepad) + Space (keyboard) + South (gamepad)
    let s1 = win.pump_with_events([
        DesktopEvent::KeyDown {
            vk: 0x57,
            is_repeat: false,
            ctrl: false,
            shift: false,
            t0_us: 10,
        },
        DesktopEvent::KeyDown {
            vk: 0x20,
            is_repeat: false,
            ctrl: false,
            shift: false,
            t0_us: 11,
        },
        btn_ev(GamepadButton::DPadUp, true),
        btn_ev(GamepadButton::South, true),
    ]);
    assert!(s1.forward);
    assert!(s1.jump);

    // Release keyboard W and Space; gamepad still holds forward & jump.
    let s2 = win.pump_with_events([
        DesktopEvent::KeyUp { vk: 0x57 },
        DesktopEvent::KeyUp { vk: 0x20 },
    ]);
    assert!(s2.forward);
    assert!(s2.jump);

    // Mouse drag adds to right-stick look on the drag frame.
    let s3 = win.pump_with_events([
        DesktopEvent::MouseButton {
            button: MouseButton::Left,
            down: true,
            x: 100,
            y: 100,
            shift: false,
            t0_us: 20,
        },
        DesktopEvent::MouseMove {
            x: 110,
            y: 105,
            lbutton: true,
            rbutton: false,
            mbutton: false,
            shift: false,
            t0_us: 21,
        },
        axis_ev(GamepadAxis::RightX, i16::MAX),
    ]);
    let expected_dx = 10.0 * 0.006 + GAMEPAD_LOOK_SENSITIVITY;
    let expected_dy = 5.0 * 0.006;
    assert!(
        (s3.mouse_dx - expected_dx).abs() < 1e-5,
        "expected {expected_dx}, got {}",
        s3.mouse_dx
    );
    assert!(
        (s3.mouse_dy - expected_dy).abs() < 1e-5,
        "expected {expected_dy}, got {}",
        s3.mouse_dy
    );

    // Next frame without mouse movement still applies right-stick look, not stale mouse delta.
    let s4 = win.pump_with_events([]);
    assert!((s4.mouse_dx - GAMEPAD_LOOK_SENSITIVITY).abs() < 1e-6);
    assert_eq!(s4.mouse_dy, 0.0);
}

#[test]
fn gamepad_input_drives_playable_game_simulation() {
    let mut win = headless_window();
    let mut game = PlayableGame::new();
    let start_pos = game.player_pos;
    let start_yaw = game.cam_yaw;
    assert!(!game.audio_muted);

    // Move forward, turn right stick, jump, and toggle mute.
    let first = win.pump_with_events([
        axis_ev(GamepadAxis::LeftY, i16::MIN),
        axis_ev(GamepadAxis::RightX, i16::MAX),
        btn_ev(GamepadButton::South, true),
        btn_ev(GamepadButton::Back, true),
    ]);
    game.step(&first, FIXED_DT);
    assert!(game.audio_muted, "Back button should toggle audio mute");
    assert!(
        (game.cam_yaw - start_yaw).abs() > 0.01,
        "right stick should rotate camera yaw"
    );

    // Keep moving for several ticks without re-toggling mute.
    for _ in 0..10 {
        let step_input = win.pump_with_events([]);
        assert!(!step_input.mute_toggled);
        game.step(&step_input, FIXED_DT);
    }
    let moved_xz = (game.player_pos[0] - start_pos[0]).hypot(game.player_pos[2] - start_pos[2]);
    assert!(
        moved_xz > 0.1,
        "player should move under left stick, moved={moved_xz}"
    );
    assert!(
        game.audio_muted,
        "mute must remain toggled while Back stays held"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_sdl3_dummy_game_window_pumps_and_presents_cleanly() {
    let dummy_driver = std::env::var("SDL_VIDEO_DRIVER")
        .or_else(|_| std::env::var("SDL_VIDEODRIVER"))
        .is_ok_and(|v| v.eq_ignore_ascii_case("dummy"));
    if !dummy_driver {
        let exe = std::env::current_exe().expect("resolve current test binary");
        let out = std::process::Command::new(exe)
            .arg("--exact")
            .arg("linux_sdl3_dummy_game_window_pumps_and_presents_cleanly")
            .arg("--nocapture")
            .env("SDL_VIDEODRIVER", "dummy")
            .env("SDL_VIDEO_DRIVER", "dummy")
            .output()
            .expect("spawn dummy-driver child test");
        assert!(
            out.status.success(),
            "dummy-driver child test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        return;
    }

    let mut win = Win32GameWindow::open("GamepadDummySdl", 64, 48, Placement::Normal)
        .expect("SDL3 dummy game window should open on Linux");
    assert_eq!(win.backend_name(), "dummy");
    assert!(win.is_open());
    let idle = win.pump();
    assert_eq!(idle, InputState::default());

    let frame = vec![0x80_u8; 64 * 48 * 4];
    win.present_bgra(&frame, 64, 48)
        .expect("SDL3 dummy game window should present BGRA frame");

    let active = win.pump_with_events([
        axis_ev(GamepadAxis::LeftY, i16::MIN),
        btn_ev(GamepadButton::South, true),
    ]);
    assert!(active.forward);
    assert!(active.jump);
}

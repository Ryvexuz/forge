use game_runtime::win32_game::InputState;
use window_input::desktop::DesktopEvent;

// XInput button bits. Keep X separate so releasing it cannot cancel a held S.
const UP: u16 = 1;
const DOWN: u16 = 2;
const LEFT: u16 = 4;
const RIGHT: u16 = 8;
const TURN_LEFT: u16 = 0x100;
const TURN_RIGHT: u16 = 0x200;
const JUMP: u16 = 0x1000;
const SPRINT: u16 = 0x2000;
const BACK_X: u16 = 0x20;

#[derive(Default)]
pub(crate) struct Controls {
    held: u16,
    pressed: u16,
    pad: u16,
    pad_ready: bool,
    button_ticks: usize,
    pub(super) muted: bool,
}

impl Controls {
    pub(crate) fn capture(&mut self, event: DesktopEvent) -> bool {
        let (vk, down, repeat, ctrl) = match event {
            DesktopEvent::KeyDown {
                vk,
                is_repeat,
                ctrl,
                ..
            } => (vk, true, is_repeat, ctrl),
            DesktopEvent::KeyUp { vk } => (vk, false, false, false),
            _ => return false,
        };
        let bit = match vk {
            0x57 => UP,
            0x53 if !ctrl => DOWN,
            0x58 => BACK_X,
            0x41 => LEFT,
            0x44 => RIGHT,
            0x51 => TURN_LEFT,
            0x45 => TURN_RIGHT,
            0x20 => JUMP,
            0x10 => SPRINT,
            0x4d if !ctrl => {
                if down && !repeat {
                    self.muted = !self.muted;
                }
                return true;
            }
            _ => return false,
        };
        if !down {
            self.held &= !bit;
        } else if !repeat && !ctrl {
            self.held |= bit;
            // A quick press and release can arrive in the same pump.
            self.pressed |= bit;
        }
        true
    }

    pub(super) fn sample_pad(&mut self, pad: Option<u16>) {
        // After a disconnect or focus change require neutral before rearming.
        self.pad_ready = pad.is_some() && (self.pad_ready || pad == Some(0));
        self.pad = if self.pad_ready { pad.unwrap_or(0) } else { 0 };
    }

    pub(in crate::habit_editor) fn forward_button(&mut self) {
        self.button_ticks = 10;
    }

    pub(in crate::habit_editor) fn tick(&mut self) -> InputState {
        let keys = self.held | self.pad | std::mem::take(&mut self.pressed);
        let step = self.button_ticks != 0;
        self.button_ticks = self.button_ticks.saturating_sub(1);
        InputState {
            forward: step || keys & UP != 0,
            backward: keys & (DOWN | BACK_X) != 0,
            left: keys & LEFT != 0,
            right: keys & RIGHT != 0,
            sprint: keys & SPRINT != 0,
            jump: keys & JUMP != 0,
            cam_left: keys & TURN_LEFT != 0,
            cam_right: keys & TURN_RIGHT != 0,
            ..InputState::default()
        }
    }
}

#[cfg(windows)]
pub(super) fn sample(hwnd: isize, probe: bool) -> (bool, Option<u16>) {
    #[repr(C)]
    #[derive(Default)]
    struct State {
        packet: u32,
        buttons: u16,
        triggers: [u8; 2],
        left_x: i16,
        left_y: i16,
        right: [i16; 2],
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetFocus() -> isize;
        fn GetForegroundWindow() -> isize;
    }
    #[link(name = "xinput9_1_0")]
    unsafe extern "system" {
        fn XInputGetState(index: u32, state: *mut State) -> u32;
    }
    // SAFETY: Both queries take no arguments and return opaque HWNDs.
    if unsafe { GetFocus() != hwnd || GetForegroundWindow() != hwnd } {
        return (false, None);
    }
    if !probe {
        return (true, None);
    }
    let mut state = State::default();
    // SAFETY: Slot zero is valid. State matches the 16-byte XINPUT_STATE
    // layout and remains exclusively borrowed for the synchronous call.
    if unsafe { XInputGetState(0, &mut state) } != 0 {
        return (true, None);
    }
    let mut keys =
        state.buttons & (UP | DOWN | LEFT | RIGHT | TURN_LEFT | TURN_RIGHT | JUMP | SPRINT);
    for (axis, lo, hi) in [(state.left_x, LEFT, RIGHT), (state.left_y, DOWN, UP)] {
        if axis > 12_000 {
            keys |= hi;
        } else if axis < -12_000 {
            keys |= lo;
        }
    }
    (true, Some(keys))
}

#[cfg(not(windows))]
pub(super) fn sample(_: isize, _: bool) -> (bool, Option<u16>) {
    (false, None)
}

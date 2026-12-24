//! Desktop window for `broadsword-game`, backed by `window_input::desktop::DesktopWindow`.

use window_input::desktop::{DesktopEvent, DesktopPlacement, DesktopWindow, DesktopWindowOptions};
use window_input::events::{
    GamepadAxis, GamepadButton, MouseButton,
    normalize_gamepad_stick as raw_normalize_gamepad_stick,
    normalize_gamepad_trigger as raw_normalize_gamepad_trigger,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Visible interactive window (default when launched directly).
    Normal,
    /// Off-screen without activation (`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`) for headless/CI smoke tests.
    /// On Linux, maps to [`Self::Headless`] per `review/linux-window-plan/PLAN.md` D3(a).
    OffScreen,
    /// Minimized without activation.
    Minimised,
    /// Headless host without opening a native OS window.
    Headless,
}

fn to_desktop_placement(placement: Placement) -> Option<DesktopPlacement> {
    match placement {
        Placement::Normal => Some(DesktopPlacement::Normal),
        Placement::Minimised => Some(DesktopPlacement::Minimised),
        Placement::Headless => None,
        Placement::OffScreen => {
            if cfg!(target_os = "linux") {
                None
            } else {
                Some(DesktopPlacement::OffScreen)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputState {
    pub forward: bool,
    pub backward: bool,
    pub left: bool,
    pub right: bool,
    pub sprint: bool,
    pub jump: bool,
    pub cam_left: bool,
    pub cam_right: bool,
    pub reset_pressed: bool,
    pub next_level_pressed: bool,
    pub mute_toggled: bool,
    pub close_requested: bool,
    pub mouse_dx: f32,
    pub mouse_dy: f32,
}

/// Default deadzone applied to normalized gamepad thumbstick axes (`[-1.0, 1.0]`).
pub const GAMEPAD_STICK_DEADZONE: f32 = 0.20;
/// Default deadzone applied to normalized gamepad trigger axes (`[0.0, 1.0]`).
pub const GAMEPAD_TRIGGER_DEADZONE: f32 = 0.15;
/// Camera look delta in radians per simulation tick at full right-stick deflection.
pub const GAMEPAD_LOOK_SENSITIVITY: f32 = 0.06;

/// Applies a symmetric axial deadzone to a normalized stick axis in `[-1.0, 1.0]`,
/// rescaling values above `deadzone` smoothly onto `[-1.0, 1.0]`.
#[must_use]
pub fn apply_stick_deadzone(value: f32, deadzone: f32) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    let clamped = value.clamp(-1.0, 1.0);
    let dz = if deadzone.is_finite() {
        deadzone.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if dz >= 1.0 {
        return 0.0;
    }
    let mag = clamped.abs();
    if mag <= dz {
        return 0.0;
    }
    let rescaled = ((mag - dz) / (1.0 - dz)).clamp(0.0, 1.0);
    rescaled.copysign(clamped)
}

/// Applies a radial deadzone to a 2D normalized stick vector `(x, y)`,
/// clamping the resulting vector magnitude to `1.0` and rescaling smoothly past `deadzone`.
#[must_use]
pub fn apply_radial_stick_deadzone(x: f32, y: f32, deadzone: f32) -> (f32, f32) {
    let sx = if x.is_finite() {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let sy = if y.is_finite() {
        y.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let dz = if deadzone.is_finite() {
        deadzone.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if dz >= 1.0 {
        return (0.0, 0.0);
    }
    let mag = sx.hypot(sy);
    if mag <= dz || mag == 0.0 {
        return (0.0, 0.0);
    }
    let clamped_mag = mag.min(1.0);
    let rescaled = ((clamped_mag - dz) / (1.0 - dz)).clamp(0.0, 1.0);
    let scale = rescaled / mag;
    ((sx * scale).clamp(-1.0, 1.0), (sy * scale).clamp(-1.0, 1.0))
}

/// Applies a deadzone to a normalized trigger axis in `[0.0, 1.0]`,
/// rescaling values above `deadzone` smoothly onto `[0.0, 1.0]`.
#[must_use]
pub fn apply_trigger_deadzone(value: f32, deadzone: f32) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    let clamped = value.clamp(0.0, 1.0);
    let dz = if deadzone.is_finite() {
        deadzone.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if dz >= 1.0 || clamped <= dz {
        return 0.0;
    }
    ((clamped - dz) / (1.0 - dz)).clamp(0.0, 1.0)
}

/// Normalizes a raw `i16` thumbstick axis (`i16::MIN..=i16::MAX`) to `[-1.0, 1.0]`
/// with rescaled deadzone suppression.
#[must_use]
pub fn normalize_gamepad_stick(raw: i16, deadzone: f32) -> f32 {
    apply_stick_deadzone(raw_normalize_gamepad_stick(raw), deadzone)
}

/// Normalizes a raw `i16` trigger axis (`0..=i16::MAX`, clamping negative values to `0.0`)
/// to `[0.0, 1.0]` with rescaled deadzone suppression.
#[must_use]
pub fn normalize_gamepad_trigger(raw: i16, deadzone: f32) -> f32 {
    apply_trigger_deadzone(raw_normalize_gamepad_trigger(raw), deadzone)
}

/// Normalizes a raw `i16` gamepad axis using the default stick or trigger deadzone.
#[must_use]
pub fn normalize_gamepad_axis(axis: GamepadAxis, raw: i16) -> f32 {
    if axis.is_trigger() {
        normalize_gamepad_trigger(raw, GAMEPAD_TRIGGER_DEADZONE)
    } else {
        normalize_gamepad_stick(raw, GAMEPAD_STICK_DEADZONE)
    }
}

const VK_SHIFT: usize = 0x10;
const VK_ESCAPE: usize = 0x1B;
const VK_SPACE: usize = 0x20;
const VK_LEFT: usize = 0x25;
const VK_UP: usize = 0x26;
const VK_RIGHT: usize = 0x27;
const VK_DOWN: usize = 0x28;

#[derive(Default)]
struct HeldKeys {
    w: bool,
    s: bool,
    a: bool,
    d: bool,
    up: bool,
    down: bool,
    left: bool,
    right: bool,
    q: bool,
    e: bool,
    shift: bool,
    space: bool,
    reset: Presses,
    next: Presses,
    mute: Presses,
    dragging: bool,
    last_mouse: (i32, i32),
    mouse_dx: f32,
    mouse_dy: f32,
}

/// A second physical press can arrive before even the first tick. Each
/// action has one bit in InputState, so deliver them on successive ticks.
#[derive(Default)]
struct Presses {
    keyboard_down: bool,
    pending: usize,
}

impl Presses {
    fn key(&mut self, down: bool, repeat: bool) {
        if update_button_edge(&mut self.keyboard_down, down) && !repeat {
            self.push();
        }
    }

    fn push(&mut self) {
        self.pending = self.pending.saturating_add(1);
    }

    fn take(&mut self) -> bool {
        let pressed = self.pending != 0;
        self.pending = self.pending.saturating_sub(1);
        pressed
    }
}

#[derive(Default)]
struct GamepadState {
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
    left_trigger: f32,
    right_trigger: f32,
    dpad_up: bool,
    dpad_down: bool,
    dpad_left: bool,
    dpad_right: bool,
    south: bool,
    east: bool,
    west: bool,
    north: bool,
    back: bool,
    guide: bool,
    start: bool,
    left_stick: bool,
    right_stick: bool,
    left_shoulder: bool,
    right_shoulder: bool,
}

fn set_key(keys: &mut HeldKeys, vk: usize, down: bool, is_repeat: bool) {
    match vk {
        0x57 => keys.w = down,
        0x53 => keys.s = down,
        0x41 => keys.a = down,
        0x44 => keys.d = down,
        VK_UP => keys.up = down,
        VK_DOWN => keys.down = down,
        VK_LEFT => keys.left = down,
        VK_RIGHT => keys.right = down,
        0x51 => keys.q = down,
        0x45 => keys.e = down,
        VK_SHIFT => keys.shift = down,
        VK_SPACE => keys.space = down,
        0x52 => keys.reset.key(down, is_repeat),
        0x4E => keys.next.key(down, is_repeat),
        0x4D => keys.mute.key(down, is_repeat),
        _ => {}
    }
}

fn set_gamepad_axis(gamepad: &mut GamepadState, axis: GamepadAxis, raw_value: i16) {
    match axis {
        GamepadAxis::LeftX => {
            gamepad.left_x = normalize_gamepad_stick(raw_value, GAMEPAD_STICK_DEADZONE);
        }
        GamepadAxis::LeftY => {
            gamepad.left_y = normalize_gamepad_stick(raw_value, GAMEPAD_STICK_DEADZONE);
        }
        GamepadAxis::RightX => {
            gamepad.right_x = raw_normalize_gamepad_stick(raw_value);
        }
        GamepadAxis::RightY => {
            gamepad.right_y = raw_normalize_gamepad_stick(raw_value);
        }
        GamepadAxis::LeftTrigger => {
            gamepad.left_trigger = normalize_gamepad_trigger(raw_value, GAMEPAD_TRIGGER_DEADZONE);
        }
        GamepadAxis::RightTrigger => {
            gamepad.right_trigger = normalize_gamepad_trigger(raw_value, GAMEPAD_TRIGGER_DEADZONE);
        }
    }
}

fn update_button_edge(slot: &mut bool, down: bool) -> bool {
    let was_down = *slot;
    *slot = down;
    down && !was_down
}

fn set_gamepad_button(
    gamepad: &mut GamepadState,
    keys: &mut HeldKeys,
    closed: &mut bool,
    button: GamepadButton,
    down: bool,
) {
    match button {
        GamepadButton::DPadUp => gamepad.dpad_up = down,
        GamepadButton::DPadDown => gamepad.dpad_down = down,
        GamepadButton::DPadLeft => gamepad.dpad_left = down,
        GamepadButton::DPadRight => gamepad.dpad_right = down,
        GamepadButton::South => gamepad.south = down,
        GamepadButton::West => gamepad.west = down,
        GamepadButton::LeftStick => gamepad.left_stick = down,
        GamepadButton::LeftShoulder => gamepad.left_shoulder = down,
        GamepadButton::RightShoulder => gamepad.right_shoulder = down,
        GamepadButton::North => {
            if update_button_edge(&mut gamepad.north, down) {
                keys.reset.push();
            }
        }
        GamepadButton::East => {
            if update_button_edge(&mut gamepad.east, down) {
                keys.next.push();
            }
        }
        GamepadButton::Back => {
            if update_button_edge(&mut gamepad.back, down) {
                keys.mute.push();
            }
        }
        GamepadButton::RightStick => {
            if update_button_edge(&mut gamepad.right_stick, down) {
                keys.mute.push();
            }
        }
        GamepadButton::Start => {
            if update_button_edge(&mut gamepad.start, down) {
                *closed = true;
            }
        }
        GamepadButton::Guide => {
            if update_button_edge(&mut gamepad.guide, down) {
                *closed = true;
            }
        }
    }
}

pub struct Win32GameWindow {
    inner: Option<DesktopWindow>,
    width: usize,
    height: usize,
    keys: HeldKeys,
    gamepad: GamepadState,
    closed: bool,
}

impl Win32GameWindow {
    pub fn open(
        title: &str,
        width: usize,
        height: usize,
        placement: Placement,
    ) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err(format!("window size {width}x{height} is invalid"));
        }
        let inner = match to_desktop_placement(placement) {
            Some(desktop_placement) => Some(DesktopWindow::open(
                title,
                width,
                height,
                desktop_placement,
                DesktopWindowOptions {
                    class_name: "BroadswordGameWindow",
                    use_arrow_cursor: true,
                    offscreen_tool_ex_style: true,
                    global_message_pump: false,
                },
            )?),
            None => None,
        };
        Ok(Self {
            inner,
            width,
            height,
            keys: HeldKeys::default(),
            gamepad: GamepadState::default(),
            closed: false,
        })
    }

    pub fn backend_name(&self) -> &'static str {
        self.inner
            .as_ref()
            .map_or("headless", DesktopWindow::backend_name)
    }

    pub fn hwnd(&self) -> isize {
        self.inner.as_ref().map_or(0, DesktopWindow::hwnd)
    }

    /// The native window, unless the game runs headless.
    pub(crate) const fn desktop(&self) -> Option<&DesktopWindow> {
        self.inner.as_ref()
    }

    pub fn is_open(&self) -> bool {
        !(self.closed
            || self
                .inner
                .as_ref()
                .is_some_and(DesktopWindow::close_requested))
    }

    /// Applies a single [`DesktopEvent`] to the window's input state without draining the OS queue.
    pub fn handle_event(&mut self, ev: DesktopEvent) {
        match ev {
            DesktopEvent::Close => self.closed = true,
            DesktopEvent::KillFocus => {
                self.keys = HeldKeys::default();
                self.gamepad = GamepadState::default();
            }
            DesktopEvent::KeyDown { vk, is_repeat, .. } => {
                if vk == VK_ESCAPE {
                    self.closed = true;
                } else {
                    set_key(&mut self.keys, vk, true, is_repeat);
                }
            }
            DesktopEvent::KeyUp { vk } => {
                set_key(&mut self.keys, vk, false, false);
            }
            DesktopEvent::MouseButton {
                button: MouseButton::Left,
                down,
                x,
                y,
                ..
            } => {
                self.keys.dragging = down;
                if down {
                    self.keys.last_mouse = (x, y);
                }
            }
            DesktopEvent::MouseMove { x, y, lbutton, .. } => {
                if self.keys.dragging && lbutton {
                    let dx = x - self.keys.last_mouse.0;
                    let dy = y - self.keys.last_mouse.1;
                    self.keys.last_mouse = (x, y);
                    self.keys.mouse_dx += dx as f32 * 0.006;
                    self.keys.mouse_dy += dy as f32 * 0.006;
                } else if !lbutton {
                    self.keys.dragging = false;
                }
            }
            DesktopEvent::GamepadAxis { axis, value, .. } => {
                set_gamepad_axis(&mut self.gamepad, axis, value);
            }
            DesktopEvent::GamepadButton { button, down, .. } => {
                set_gamepad_button(
                    &mut self.gamepad,
                    &mut self.keys,
                    &mut self.closed,
                    button,
                    down,
                );
            }
            _ => {}
        }
    }

    /// Drain the OS queue even on a render frame with no simulation ticks.
    /// A close request takes effect immediately. Presses and drag distance
    /// stay pending until a tick, or until focus loss clears all controls.
    #[must_use]
    pub fn poll_events(&mut self) -> bool {
        if let Some(inner) = self.inner.as_mut() {
            for event in inner.pump_events() {
                self.handle_event(event);
            }
        }
        self.is_open()
    }

    /// Convenience for callers that process one event batch per tick.
    pub fn pump_with_events<I>(&mut self, events: I) -> InputState
    where
        I: IntoIterator<Item = DesktopEvent>,
    {
        for ev in events {
            self.handle_event(ev);
        }
        self.take_tick_input()
    }

    /// Sample held controls on every step. Consume accumulated mouse motion
    /// and at most one pending press of each action, including during catch-up.
    #[must_use]
    pub fn take_tick_input(&mut self) -> InputState {
        let (look_x, look_y) = apply_radial_stick_deadzone(
            self.gamepad.right_x,
            self.gamepad.right_y,
            GAMEPAD_STICK_DEADZONE,
        );
        let input = InputState {
            forward: self.keys.w
                || self.keys.up
                || self.gamepad.dpad_up
                || self.gamepad.left_y < 0.0,
            backward: self.keys.s
                || self.keys.down
                || self.gamepad.dpad_down
                || self.gamepad.left_y > 0.0,
            left: self.keys.a
                || self.keys.left
                || self.gamepad.dpad_left
                || self.gamepad.left_x < 0.0,
            right: self.keys.d
                || self.keys.right
                || self.gamepad.dpad_right
                || self.gamepad.left_x > 0.0,
            sprint: self.keys.shift
                || self.gamepad.west
                || self.gamepad.left_stick
                || self.gamepad.left_trigger > 0.0
                || self.gamepad.right_trigger > 0.0,
            jump: self.keys.space || self.gamepad.south,
            cam_left: self.keys.q || self.gamepad.left_shoulder,
            cam_right: self.keys.e || self.gamepad.right_shoulder,
            reset_pressed: self.keys.reset.take(),
            next_level_pressed: self.keys.next.take(),
            mute_toggled: self.keys.mute.take(),
            close_requested: !self.is_open(),
            mouse_dx: self.keys.mouse_dx + look_x * GAMEPAD_LOOK_SENSITIVITY,
            mouse_dy: self.keys.mouse_dy + look_y * GAMEPAD_LOOK_SENSITIVITY,
        };
        self.keys.mouse_dx = 0.0;
        self.keys.mouse_dy = 0.0;
        input
    }

    /// Poll and sample immediately for a caller that advances one tick.
    pub fn pump(&mut self) -> InputState {
        let _ = self.poll_events();
        self.take_tick_input()
    }

    pub fn present_bgra(&mut self, buf: &[u8], width: usize, height: usize) -> Result<(), String> {
        if let Some(ref inner) = self.inner {
            inner.present_bgra(buf, width, height)
        } else {
            if width != self.width || height != self.height {
                return Err(format!(
                    "framebuffer is {width}x{height} but window is {}x{}",
                    self.width, self.height
                ));
            }
            let expected = width
                .checked_mul(height)
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(|| "framebuffer size overflow".to_string())?;
            if buf.len() != expected {
                return Err(format!(
                    "BGRA buffer length {} does not match expected {expected}",
                    buf.len()
                ));
            }
            Ok(())
        }
    }
}

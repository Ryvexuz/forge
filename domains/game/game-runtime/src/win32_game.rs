//! Desktop window for `broadsword-game`, backed by `window_input::desktop::DesktopWindow`.

use window_input::desktop::{DesktopEvent, DesktopPlacement, DesktopWindow, DesktopWindowOptions};
use window_input::events::MouseButton;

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
    reset_edge: bool,
    next_edge: bool,
    mute_edge: bool,
    dragging: bool,
    last_mouse: (i32, i32),
    mouse_dx: f32,
    mouse_dy: f32,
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
        0x52 if down && !is_repeat => keys.reset_edge = true,
        0x4E if down && !is_repeat => keys.next_edge = true,
        0x4D if down && !is_repeat => keys.mute_edge = true,
        _ => {}
    }
}

pub struct Win32GameWindow {
    inner: Option<DesktopWindow>,
    width: usize,
    height: usize,
    keys: HeldKeys,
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

    pub fn is_open(&self) -> bool {
        !(self.closed
            || self
                .inner
                .as_ref()
                .is_some_and(DesktopWindow::close_requested))
    }

    pub fn pump(&mut self) -> InputState {
        let events = match self.inner.as_mut() {
            Some(inner) => inner.pump_events(),
            None => Vec::new(),
        };
        for ev in events {
            match ev {
                DesktopEvent::Close => self.closed = true,
                DesktopEvent::KillFocus => self.keys = HeldKeys::default(),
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
                _ => {}
            }
        }

        let input = InputState {
            forward: self.keys.w || self.keys.up,
            backward: self.keys.s || self.keys.down,
            left: self.keys.a || self.keys.left,
            right: self.keys.d || self.keys.right,
            sprint: self.keys.shift,
            jump: self.keys.space,
            cam_left: self.keys.q,
            cam_right: self.keys.e,
            reset_pressed: self.keys.reset_edge,
            next_level_pressed: self.keys.next_edge,
            mute_toggled: self.keys.mute_edge,
            close_requested: !self.is_open(),
            mouse_dx: self.keys.mouse_dx,
            mouse_dy: self.keys.mouse_dy,
        };
        self.keys.reset_edge = false;
        self.keys.next_edge = false;
        self.keys.mute_edge = false;
        self.keys.mouse_dx = 0.0;
        self.keys.mouse_dy = 0.0;
        input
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

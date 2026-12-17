//! Viewer window backed by `window_input::desktop::DesktopWindow`: Win32 on Windows, SDL3
//! (Wayland/X11, or the `dummy` driver for headless tests) on Linux.
//!
//! Linux notes: SDL3 video is owned by the first thread that opens a window, so every `Window`
//! of a process must be opened, pumped and dropped on that thread. [`Placement::OffScreen`] is
//! refused (decision D3(a)); use [`Placement::Minimised`], which opens the window hidden.

use crate::camera::FlyInput;
use crate::framebuffer::Framebuffer;
use window_input::desktop::{DesktopEvent, DesktopPlacement, DesktopWindow, DesktopWindowOptions};

pub const VK_ESCAPE: i32 = 0x1B;
pub const VK_LEFT: i32 = 0x25;
pub const VK_SPACE: i32 = 0x20;
pub const VK_UP: i32 = 0x26;
pub const VK_RIGHT: i32 = 0x27;
pub const VK_DOWN: i32 = 0x28;

/// How the window first appears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Shown normally (takes focus, as any app window does).
    Normal,
    /// Shown far off every monitor and without activation: never steals focus and cannot be seen. For tests.
    /// Windows only; Linux refuses it (use `Minimised`).
    OffScreen,
    /// Shown minimised without activation: never steals focus. On Linux the window is created hidden.
    Minimised,
}

impl From<Placement> for DesktopPlacement {
    fn from(p: Placement) -> Self {
        match p {
            Placement::Normal => Self::Normal,
            Placement::OffScreen => Self::OffScreen,
            Placement::Minimised => Self::Minimised,
        }
    }
}

/// A desktop viewer window backed by `window_input::desktop::DesktopWindow`.
pub struct Window {
    inner: DesktopWindow,
    closed: bool,
}

impl Window {
    /// Opens a window whose client area is `width` x `height` pixels.
    pub fn open(title: &str, width: usize, height: usize, placement: Placement) -> Result<Window, String> {
        let inner = DesktopWindow::open(
            title,
            width,
            height,
            placement.into(),
            DesktopWindowOptions {
                class_name: "BroadswordRenderWindow",
                use_arrow_cursor: false,
                offscreen_tool_ex_style: false,
                global_message_pump: true,
            },
        )?;
        Ok(Self {
            inner,
            closed: false,
        })
    }

    /// Handles pending window messages. Returns false once the window was closed (or Escape pressed).
    pub fn pump(&mut self) -> bool {
        for ev in self.inner.pump_events() {
            if matches!(ev, DesktopEvent::Close) {
                self.closed = true;
            }
        }
        !(self.closed || self.inner.close_requested() || self.key_down(VK_ESCAPE))
    }

    /// True while the key is held and this window is the foreground window.
    pub fn key_down(&self, vk: i32) -> bool {
        self.inner.is_foreground_key_down(vk)
    }

    /// The fly controls: W/S forward/back, A/D left/right, E/Q up/down, arrows turn and look.
    pub fn fly_input(&self) -> FlyInput {
        FlyInput {
            forward: self.key_down(b'W' as i32),
            back: self.key_down(b'S' as i32),
            left: self.key_down(b'A' as i32),
            right: self.key_down(b'D' as i32),
            up: self.key_down(b'E' as i32),
            down: self.key_down(b'Q' as i32),
            turn_left: self.key_down(VK_LEFT),
            turn_right: self.key_down(VK_RIGHT),
            look_up: self.key_down(VK_UP),
            look_down: self.key_down(VK_DOWN),
        }
    }

    /// Copies the framebuffer into the window. The framebuffer must be the size the window was opened with.
    pub fn present(&mut self, fb: &Framebuffer) -> Result<(), String> {
        let bytes: &[u8] = bytemuck::cast_slice(fb.pixels());
        self.inner.present_bgra(bytes, fb.width(), fb.height())
    }
}

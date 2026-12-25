//! A resizable, high-resolution window for interfaces.
//!
//! [`DesktopWindow`](crate::desktop::DesktopWindow) serves games and fixed-size
//! views: one size, ASCII text, no clipboard. An interface needs more, and
//! [`UiWindow`] gives it: resizing, screen scale, full text entry with input
//! methods, clipboard text and pictures, cursor shapes and dropped files.
//!
//! Everything arrives as [`InputEvent`](crate::events::InputEvent) values, so a
//! session can be logged and replayed. Positions and sizes are in physical
//! pixels. Open, pump and drop windows on the process main thread.
//!
//! Both kinds of window can be open at once.

#[cfg(target_os = "linux")]
pub use crate::linux::ui_window::{UiWindow, Waker};
#[cfg(windows)]
pub use crate::win32_ui::{UiWindow, Waker};
#[cfg(not(any(windows, target_os = "linux")))]
pub use unsupported::{UiWindow, Waker};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiWindowOptions {
    /// Size of the content in points: pixels at a screen scale of 100%.
    pub size: (u32, u32),
    /// The smallest size the person can make it, in points.
    pub min_size: (u32, u32),
    /// Where to put the window, in screen coordinates. Wayland ignores it.
    pub position: Option<(i32, i32)>,
    /// Open windows hidden to finish the first picture before anyone sees it,
    /// and for tests.
    pub visible: bool,
}

impl Default for UiWindowOptions {
    fn default() -> Self {
        Self {
            size: (1280, 800),
            min_size: (320, 200),
            position: None,
            visible: true,
        }
    }
}

/// Shape of the mouse pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Cursor {
    #[default]
    Arrow,
    Hidden,
    Text,
    Wait,
    Progress,
    Crosshair,
    Hand,
    Move,
    NotAllowed,
    ResizeHorizontal,
    ResizeVertical,
    ResizeNwSe,
    ResizeNeSw,
}

/// Where the text caret is, in physical pixels inside the window. The input
/// method puts its list of candidates next to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaretArea {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// A picture from the clipboard. Which form it has depends on the program that
/// put it there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardImage {
    /// A PNG file.
    Png(Vec<u8>),
    /// Rows from the top, four bytes a pixel, alpha not multiplied in.
    Rgba {
        width: usize,
        height: usize,
        pixels: Vec<u8>,
    },
}

#[cfg(not(any(windows, target_os = "linux")))]
mod unsupported {
    use super::{CaretArea, ClipboardImage, Cursor, UiWindowOptions};
    use crate::desktop::NativeWindowHandle;
    use crate::events::{InputEvent, WindowId};
    use std::time::Duration;

    const MESSAGE: &str = "interface windows are only implemented on Linux and Windows";

    /// Cannot be created here, so its other methods never run.
    pub struct UiWindow(std::convert::Infallible);

    #[derive(Clone)]
    pub struct Waker(std::convert::Infallible);

    impl Waker {
        pub fn wake(&self) {
            match self.0 {}
        }
    }

    impl UiWindow {
        pub fn open(_title: &str, _options: UiWindowOptions) -> Result<Self, String> {
            Err(MESSAGE.to_string())
        }
        pub fn id(&self) -> WindowId {
            match self.0 {}
        }
        pub fn native_handle(&self) -> NativeWindowHandle {
            match self.0 {}
        }
        pub fn waker(&self) -> Waker {
            match self.0 {}
        }
        pub fn now_us(&self) -> u64 {
            match self.0 {}
        }
        pub fn pump(&mut self) -> Vec<InputEvent> {
            match self.0 {}
        }
        pub fn wait(&self, _timeout: Duration) {
            match self.0 {}
        }
        pub fn size(&self) -> (u32, u32) {
            match self.0 {}
        }
        pub fn scale(&self) -> f32 {
            match self.0 {}
        }
        pub fn position(&self) -> Option<(i32, i32)> {
            match self.0 {}
        }
        pub fn set_position(&self, _x: i32, _y: i32) {
            match self.0 {}
        }
        pub fn set_size(&self, _points: (u32, u32)) {
            match self.0 {}
        }
        pub fn has_focus(&self) -> bool {
            match self.0 {}
        }
        pub fn is_minimised(&self) -> bool {
            match self.0 {}
        }
        pub fn set_title(&self, _title: &str) {
            match self.0 {}
        }
        pub fn show(&self) {
            match self.0 {}
        }
        pub fn focus(&self) {
            match self.0 {}
        }
        pub fn hold_mouse(&self, _held: bool) {
            match self.0 {}
        }
        pub fn set_cursor(&mut self, _cursor: Cursor) {
            match self.0 {}
        }
        pub fn set_text_area(&mut self, _caret: Option<CaretArea>) {
            match self.0 {}
        }
        pub fn cancel_composition(&self) {
            match self.0 {}
        }
        pub fn clipboard_text(&self) -> Option<String> {
            match self.0 {}
        }
        pub fn set_clipboard_text(&self, _text: &str) -> Result<(), String> {
            match self.0 {}
        }
        pub fn clipboard_image(&self) -> Option<ClipboardImage> {
            match self.0 {}
        }
        pub fn set_clipboard_image(
            &self,
            _png: Vec<u8>,
            _width: usize,
            _height: usize,
            _rgba: &[u8],
        ) -> Result<(), String> {
            match self.0 {}
        }
        pub fn present_bgra(&self, _bgra: &[u8], _w: usize, _h: usize) -> Result<(), String> {
            match self.0 {}
        }
    }
}

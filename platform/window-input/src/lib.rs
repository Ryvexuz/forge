//! Broadsword node 1.1: multi-window desktop host (Win32 on Windows, SDL3 on Linux),
//! input events, pen decoding, and latency measurement.

pub mod desktop;
#[cfg(any(windows, test))]
mod dib;
pub mod events;
pub mod gamepad;
pub mod host;
pub mod latency;
#[cfg(target_os = "linux")]
pub(crate) mod linux;
pub mod locale;
pub mod pen;
pub mod ui_window;
pub mod win32;
#[cfg(windows)]
mod win32_mouse;
#[cfg(windows)]
mod win32_ui;

#[cfg(target_os = "linux")]
pub use linux::sdl3::{SDL_INIT_LOCK, load_sdl3, sdl3_library_file};

//! Broadsword node 1.1: multi-window desktop host (Win32 on Windows, SDL3 on Linux),
//! input events, pen decoding, and latency measurement.

pub mod desktop;
pub mod events;
pub mod latency;
#[cfg(target_os = "linux")]
pub(crate) mod linux;
pub mod pen;
pub mod win32;

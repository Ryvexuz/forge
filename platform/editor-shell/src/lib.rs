//! Node 1.5 (`editor-shell`): std-only UI framework, docking shell, mode switcher,
//! software painter, and out-of-process C ABI plugin host.

pub mod atlas;
pub mod dock;
pub mod frame;
pub mod fuzzy;
pub mod hotkey;
pub mod layout_cmd;
pub mod layout_file;
pub mod mode;
pub mod mru;
pub mod paint;
pub mod panel;
pub mod plugin;
pub mod plugin_abi;
pub mod plugin_dll;
pub mod protocol;
pub mod services;
pub mod theme;
pub mod viewport_state;
pub mod win32;

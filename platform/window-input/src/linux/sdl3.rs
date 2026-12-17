//! Minimal hand-declared SDL3 C ABI subset and runtime dynamic loader for Linux.
//!
//! Loads `libSDL3.so.0` at runtime through `foundation::dynlib::DynLib` (zero build-time link
//! dependencies, zero GPL linkage). Enforces SDL >= 3.2.0, compile-time struct layout assertions,
//! process-wide `OnceLock` initialization, and single-thread ownership of the SDL video subsystem.

#![allow(dead_code)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{align_of, offset_of, size_of};
use foundation::dynlib::DynLib;
use foundation::native::{NativeLib, resolve_from_manifest_or_cwd};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;

/// Default Linux shared-object SONAME for SDL3 (no hardcoded filesystem paths).
pub const SDL3_SONAME: &str = "libSDL3.so.0";

/// Pinned source-built SDL3 SDK package directory names searched under configured SDK roots.
const SDL3_SDK_SUBDIRS: &[&str] = &["sdl3-3.4.22-linux-x86_64", "sdl3-3.4.22"];

/// Minimum required SDL3 runtime version: 3.2.0 (`major * 1_000_000 + minor * 1_000 + micro`).
pub const MIN_SDL_VERSION: i32 = 3_002_000;

/// Subsystem initialization flags (`SDL_InitFlags`).
pub const SDL_INIT_VIDEO: u32 = 0x0000_0020;
pub const SDL_INIT_GAMEPAD: u32 = 0x0000_2000;

/// Window creation and state flags (`SDL_WindowFlags`).
pub const SDL_WINDOW_HIDDEN: u64 = 0x0000_0000_0000_0008;
pub const SDL_WINDOW_MINIMIZED: u64 = 0x0000_0000_0000_0040;
pub const SDL_WINDOW_INPUT_FOCUS: u64 = 0x0000_0000_0000_0200;

/// Surface flags (`SDL_SurfaceFlags`).
pub const SDL_SURFACE_LOCK_NEEDED: u32 = 0x0000_0002;

/// SDL3 event type discriminants (`SDL_EventType`).
pub const SDL_EVENT_QUIT: u32 = 0x0100;
pub const SDL_EVENT_WINDOW_SHOWN: u32 = 0x0202;
pub const SDL_EVENT_WINDOW_HIDDEN: u32 = 0x0203;
pub const SDL_EVENT_WINDOW_RESIZED: u32 = 0x0206;
pub const SDL_EVENT_WINDOW_FOCUS_GAINED: u32 = 0x020E;
pub const SDL_EVENT_WINDOW_FOCUS_LOST: u32 = 0x020F;
pub const SDL_EVENT_WINDOW_CLOSE_REQUESTED: u32 = 0x0210;
pub const SDL_EVENT_WINDOW_DESTROYED: u32 = 0x0219;
pub const SDL_EVENT_KEY_DOWN: u32 = 0x0300;
pub const SDL_EVENT_KEY_UP: u32 = 0x0301;
pub const SDL_EVENT_TEXT_EDITING: u32 = 0x0302;
pub const SDL_EVENT_TEXT_INPUT: u32 = 0x0303;
pub const SDL_EVENT_MOUSE_MOTION: u32 = 0x0400;
pub const SDL_EVENT_MOUSE_BUTTON_DOWN: u32 = 0x0401;
pub const SDL_EVENT_MOUSE_BUTTON_UP: u32 = 0x0402;
pub const SDL_EVENT_MOUSE_WHEEL: u32 = 0x0403;
pub const SDL_EVENT_GAMEPAD_AXIS_MOTION: u32 = 0x0650;
pub const SDL_EVENT_GAMEPAD_BUTTON_DOWN: u32 = 0x0651;
pub const SDL_EVENT_GAMEPAD_BUTTON_UP: u32 = 0x0652;
pub const SDL_EVENT_GAMEPAD_ADDED: u32 = 0x0653;
pub const SDL_EVENT_GAMEPAD_REMOVED: u32 = 0x0654;
pub const SDL_EVENT_PEN_PROXIMITY_IN: u32 = 0x1300;
pub const SDL_EVENT_PEN_PROXIMITY_OUT: u32 = 0x1301;
pub const SDL_EVENT_PEN_DOWN: u32 = 0x1302;
pub const SDL_EVENT_PEN_UP: u32 = 0x1303;
pub const SDL_EVENT_PEN_BUTTON_DOWN: u32 = 0x1304;
pub const SDL_EVENT_PEN_BUTTON_UP: u32 = 0x1305;
pub const SDL_EVENT_PEN_MOTION: u32 = 0x1306;
pub const SDL_EVENT_PEN_AXIS: u32 = 0x1307;
pub const SDL_EVENT_USER: u32 = 0x8000;
pub const SDL_EVENT_LAST: u32 = 0xFFFF;

/// SDL3 keyboard modifier flags (`SDL_Keymod`).
pub const SDL_KMOD_LSHIFT: u16 = 0x0001;
pub const SDL_KMOD_RSHIFT: u16 = 0x0002;
pub const SDL_KMOD_SHIFT: u16 = SDL_KMOD_LSHIFT | SDL_KMOD_RSHIFT;
pub const SDL_KMOD_LCTRL: u16 = 0x0040;
pub const SDL_KMOD_RCTRL: u16 = 0x0080;
pub const SDL_KMOD_CTRL: u16 = SDL_KMOD_LCTRL | SDL_KMOD_RCTRL;
pub const SDL_KMOD_LALT: u16 = 0x0100;
pub const SDL_KMOD_RALT: u16 = 0x0200;
pub const SDL_KMOD_ALT: u16 = SDL_KMOD_LALT | SDL_KMOD_RALT;

/// SDL3 mouse buttons and state masks.
pub const SDL_BUTTON_LEFT: u8 = 1;
pub const SDL_BUTTON_MIDDLE: u8 = 2;
pub const SDL_BUTTON_RIGHT: u8 = 3;
pub const SDL_BUTTON_LMASK: u32 = 1 << 0;
pub const SDL_BUTTON_MMASK: u32 = 1 << 1;
pub const SDL_BUTTON_RMASK: u32 = 1 << 2;
pub const SDL_MOUSEWHEEL_NORMAL: u32 = 0;
pub const SDL_MOUSEWHEEL_FLIPPED: u32 = 1;
pub const SDL_PEN_MOUSEID: u32 = 0xFFFF_FFFE;

/// SDL3 pen flags and axes.
pub const SDL_PEN_INPUT_DOWN: u32 = 1 << 0;
pub const SDL_PEN_AXIS_PRESSURE: u32 = 0;
pub const SDL_PEN_AXIS_XTILT: u32 = 1;
pub const SDL_PEN_AXIS_YTILT: u32 = 2;
pub const SDL_PEN_AXIS_ROTATION: u32 = 4;

/// SDL3 gamepad axes (`SDL_GamepadAxis`).
pub const SDL_GAMEPAD_AXIS_LEFTX: u8 = 0;
pub const SDL_GAMEPAD_AXIS_LEFTY: u8 = 1;
pub const SDL_GAMEPAD_AXIS_RIGHTX: u8 = 2;
pub const SDL_GAMEPAD_AXIS_RIGHTY: u8 = 3;
pub const SDL_GAMEPAD_AXIS_LEFT_TRIGGER: u8 = 4;
pub const SDL_GAMEPAD_AXIS_RIGHT_TRIGGER: u8 = 5;

/// SDL3 gamepad buttons (`SDL_GamepadButton`).
pub const SDL_GAMEPAD_BUTTON_SOUTH: u8 = 0;
pub const SDL_GAMEPAD_BUTTON_EAST: u8 = 1;
pub const SDL_GAMEPAD_BUTTON_WEST: u8 = 2;
pub const SDL_GAMEPAD_BUTTON_NORTH: u8 = 3;
pub const SDL_GAMEPAD_BUTTON_BACK: u8 = 4;
pub const SDL_GAMEPAD_BUTTON_GUIDE: u8 = 5;
pub const SDL_GAMEPAD_BUTTON_START: u8 = 6;
pub const SDL_GAMEPAD_BUTTON_LEFT_STICK: u8 = 7;
pub const SDL_GAMEPAD_BUTTON_RIGHT_STICK: u8 = 8;
pub const SDL_GAMEPAD_BUTTON_LEFT_SHOULDER: u8 = 9;
pub const SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER: u8 = 10;
pub const SDL_GAMEPAD_BUTTON_DPAD_UP: u8 = 11;
pub const SDL_GAMEPAD_BUTTON_DPAD_DOWN: u8 = 12;
pub const SDL_GAMEPAD_BUTTON_DPAD_LEFT: u8 = 13;
pub const SDL_GAMEPAD_BUTTON_DPAD_RIGHT: u8 = 14;

/// SDL3 pixel formats (`SDL_PixelFormat`).
pub const SDL_PIXELFORMAT_UNKNOWN: u32 = 0;
pub const SDL_PIXELFORMAT_XRGB8888: u32 = 0x1616_1804;
pub const SDL_PIXELFORMAT_RGBX8888: u32 = 0x1626_1804;
pub const SDL_PIXELFORMAT_ARGB8888: u32 = 0x1636_2004;
pub const SDL_PIXELFORMAT_RGBA8888: u32 = 0x1646_2004;
pub const SDL_PIXELFORMAT_XBGR8888: u32 = 0x1656_1804;
pub const SDL_PIXELFORMAT_BGRX8888: u32 = 0x1666_1804;
pub const SDL_PIXELFORMAT_ABGR8888: u32 = 0x1676_2004;
pub const SDL_PIXELFORMAT_BGRA8888: u32 = 0x1686_2004;

/// Byte-order BGRX32 format (ignore source alpha).
#[cfg(target_endian = "little")]
pub const SDL_PIXELFORMAT_BGRX32: u32 = SDL_PIXELFORMAT_XRGB8888;
#[cfg(target_endian = "big")]
pub const SDL_PIXELFORMAT_BGRX32: u32 = SDL_PIXELFORMAT_BGRX8888;

/// SDL3 window property and hint names.
pub const SDL_PROP_WINDOW_WAYLAND_DISPLAY_POINTER: &CStr = c"SDL.window.wayland.display";
pub const SDL_PROP_WINDOW_WAYLAND_SURFACE_POINTER: &CStr = c"SDL.window.wayland.surface";
pub const SDL_PROP_WINDOW_X11_DISPLAY_POINTER: &CStr = c"SDL.window.x11.display";
pub const SDL_PROP_WINDOW_X11_SCREEN_NUMBER: &CStr = c"SDL.window.x11.screen";
pub const SDL_PROP_WINDOW_X11_WINDOW_NUMBER: &CStr = c"SDL.window.x11.window";
pub const SDL_HINT_VIDEO_DRIVER: &CStr = c"SDL_VIDEO_DRIVER";

/// Opaque SDL3 window handle.
#[repr(C)]
pub struct SdlWindow {
    _private: [u8; 0],
}

/// Opaque SDL3 gamepad handle.
#[repr(C)]
pub struct SdlGamepad {
    _private: [u8; 0],
}

/// SDL3 software window surface (`SDL_Surface`).
#[repr(C)]
pub struct SdlSurface {
    pub flags: u32,
    pub format: u32,
    pub w: c_int,
    pub h: c_int,
    pub pitch: c_int,
    pub pixels: *mut c_void,
    pub refcount: c_int,
    pub reserved: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlCommonEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlWindowEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub data1: i32,
    pub data2: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlKeyboardEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub which: u32,
    pub scancode: u32,
    pub key: u32,
    pub r#mod: u16,
    pub raw: u16,
    pub down: bool,
    pub repeat: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlTextInputEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub text: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SdlMouseMotionEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub which: u32,
    pub state: u32,
    pub x: f32,
    pub y: f32,
    pub xrel: f32,
    pub yrel: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SdlMouseButtonEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub which: u32,
    pub button: u8,
    pub down: bool,
    pub clicks: u8,
    pub padding: u8,
    pub x: f32,
    pub y: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SdlMouseWheelEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub which: u32,
    pub x: f32,
    pub y: f32,
    pub direction: u32,
    pub mouse_x: f32,
    pub mouse_y: f32,
    pub integer_x: i32,
    pub integer_y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlPenProximityEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub which: u32,
    pub pen_state: u32,
    pub device_type: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SdlPenTouchEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub which: u32,
    pub pen_state: u32,
    pub x: f32,
    pub y: f32,
    pub eraser: bool,
    pub down: bool,
    pub device_type: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SdlPenMotionEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub which: u32,
    pub pen_state: u32,
    pub x: f32,
    pub y: f32,
    pub device_type: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SdlPenAxisEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub which: u32,
    pub pen_state: u32,
    pub x: f32,
    pub y: f32,
    pub axis: u32,
    pub value: f32,
    pub device_type: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlGamepadAxisEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub which: u32,
    pub axis: u8,
    pub padding1: u8,
    pub padding2: u8,
    pub padding3: u8,
    pub value: i16,
    pub padding4: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlGamepadButtonEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub which: u32,
    pub button: u8,
    pub down: bool,
    pub padding1: u8,
    pub padding2: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlGamepadDeviceEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub which: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlUserEvent {
    pub r#type: u32,
    pub reserved: u32,
    pub timestamp: u64,
    pub window_id: u32,
    pub code: i32,
    pub data1: *mut c_void,
    pub data2: *mut c_void,
}

/// 128-byte SDL3 event union (`SDL_Event`).
#[repr(C)]
#[derive(Clone, Copy)]
pub union SdlEvent {
    pub r#type: u32,
    pub common: SdlCommonEvent,
    pub window: SdlWindowEvent,
    pub key: SdlKeyboardEvent,
    pub text: SdlTextInputEvent,
    pub motion: SdlMouseMotionEvent,
    pub button: SdlMouseButtonEvent,
    pub wheel: SdlMouseWheelEvent,
    pub gdevice: SdlGamepadDeviceEvent,
    pub gaxis: SdlGamepadAxisEvent,
    pub gbutton: SdlGamepadButtonEvent,
    pub pproximity: SdlPenProximityEvent,
    pub ptouch: SdlPenTouchEvent,
    pub pmotion: SdlPenMotionEvent,
    pub paxis: SdlPenAxisEvent,
    pub user: SdlUserEvent,
    pub padding: [u8; 128],
}

impl SdlEvent {
    pub const fn zeroed() -> Self {
        Self { padding: [0; 128] }
    }
}

// Compile-time ABI size, alignment, and field-offset assertions for LP64 Linux targets.
const _: () = {
    assert!(size_of::<SdlEvent>() == 128);
    assert!(align_of::<SdlEvent>() == 8);

    assert!(size_of::<SdlCommonEvent>() == 16);
    assert!(offset_of!(SdlCommonEvent, r#type) == 0);
    assert!(offset_of!(SdlCommonEvent, reserved) == 4);
    assert!(offset_of!(SdlCommonEvent, timestamp) == 8);

    assert!(size_of::<SdlWindowEvent>() == 32);
    assert!(offset_of!(SdlWindowEvent, timestamp) == 8);
    assert!(offset_of!(SdlWindowEvent, window_id) == 16);
    assert!(offset_of!(SdlWindowEvent, data1) == 20);
    assert!(offset_of!(SdlWindowEvent, data2) == 24);

    assert!(size_of::<SdlKeyboardEvent>() == 40);
    assert!(offset_of!(SdlKeyboardEvent, window_id) == 16);
    assert!(offset_of!(SdlKeyboardEvent, which) == 20);
    assert!(offset_of!(SdlKeyboardEvent, scancode) == 24);
    assert!(offset_of!(SdlKeyboardEvent, key) == 28);
    assert!(offset_of!(SdlKeyboardEvent, r#mod) == 32);
    assert!(offset_of!(SdlKeyboardEvent, raw) == 34);
    assert!(offset_of!(SdlKeyboardEvent, down) == 36);
    assert!(offset_of!(SdlKeyboardEvent, repeat) == 37);

    assert!(offset_of!(SdlTextInputEvent, window_id) == 16);
    #[cfg(target_pointer_width = "64")]
    {
        assert!(size_of::<SdlTextInputEvent>() == 32);
        assert!(offset_of!(SdlTextInputEvent, text) == 24);
    }

    assert!(size_of::<SdlMouseMotionEvent>() == 48);
    assert!(offset_of!(SdlMouseMotionEvent, window_id) == 16);
    assert!(offset_of!(SdlMouseMotionEvent, which) == 20);
    assert!(offset_of!(SdlMouseMotionEvent, state) == 24);
    assert!(offset_of!(SdlMouseMotionEvent, x) == 28);
    assert!(offset_of!(SdlMouseMotionEvent, y) == 32);
    assert!(offset_of!(SdlMouseMotionEvent, xrel) == 36);
    assert!(offset_of!(SdlMouseMotionEvent, yrel) == 40);

    assert!(size_of::<SdlMouseButtonEvent>() == 40);
    assert!(offset_of!(SdlMouseButtonEvent, window_id) == 16);
    assert!(offset_of!(SdlMouseButtonEvent, which) == 20);
    assert!(offset_of!(SdlMouseButtonEvent, button) == 24);
    assert!(offset_of!(SdlMouseButtonEvent, down) == 25);
    assert!(offset_of!(SdlMouseButtonEvent, clicks) == 26);
    assert!(offset_of!(SdlMouseButtonEvent, padding) == 27);
    assert!(offset_of!(SdlMouseButtonEvent, x) == 28);
    assert!(offset_of!(SdlMouseButtonEvent, y) == 32);

    assert!(size_of::<SdlMouseWheelEvent>() == 56);
    assert!(offset_of!(SdlMouseWheelEvent, window_id) == 16);
    assert!(offset_of!(SdlMouseWheelEvent, which) == 20);
    assert!(offset_of!(SdlMouseWheelEvent, x) == 24);
    assert!(offset_of!(SdlMouseWheelEvent, y) == 28);
    assert!(offset_of!(SdlMouseWheelEvent, direction) == 32);
    assert!(offset_of!(SdlMouseWheelEvent, mouse_x) == 36);
    assert!(offset_of!(SdlMouseWheelEvent, mouse_y) == 40);
    assert!(offset_of!(SdlMouseWheelEvent, integer_x) == 44);
    assert!(offset_of!(SdlMouseWheelEvent, integer_y) == 48);

    assert!(size_of::<SdlPenProximityEvent>() == 32);
    assert!(offset_of!(SdlPenProximityEvent, window_id) == 16);
    assert!(offset_of!(SdlPenProximityEvent, which) == 20);

    assert!(size_of::<SdlPenTouchEvent>() == 48);
    assert!(offset_of!(SdlPenTouchEvent, window_id) == 16);
    assert!(offset_of!(SdlPenTouchEvent, which) == 20);
    assert!(offset_of!(SdlPenTouchEvent, pen_state) == 24);
    assert!(offset_of!(SdlPenTouchEvent, x) == 28);
    assert!(offset_of!(SdlPenTouchEvent, y) == 32);
    assert!(offset_of!(SdlPenTouchEvent, eraser) == 36);
    assert!(offset_of!(SdlPenTouchEvent, down) == 37);

    assert!(size_of::<SdlPenMotionEvent>() == 40);
    assert!(offset_of!(SdlPenMotionEvent, window_id) == 16);
    assert!(offset_of!(SdlPenMotionEvent, which) == 20);
    assert!(offset_of!(SdlPenMotionEvent, pen_state) == 24);
    assert!(offset_of!(SdlPenMotionEvent, x) == 28);
    assert!(offset_of!(SdlPenMotionEvent, y) == 32);

    assert!(size_of::<SdlPenAxisEvent>() == 48);
    assert!(offset_of!(SdlPenAxisEvent, window_id) == 16);
    assert!(offset_of!(SdlPenAxisEvent, which) == 20);
    assert!(offset_of!(SdlPenAxisEvent, pen_state) == 24);
    assert!(offset_of!(SdlPenAxisEvent, x) == 28);
    assert!(offset_of!(SdlPenAxisEvent, y) == 32);
    assert!(offset_of!(SdlPenAxisEvent, axis) == 36);
    assert!(offset_of!(SdlPenAxisEvent, value) == 40);

    assert!(size_of::<SdlGamepadAxisEvent>() == 32);
    assert!(align_of::<SdlGamepadAxisEvent>() == 8);
    assert!(offset_of!(SdlGamepadAxisEvent, r#type) == 0);
    assert!(offset_of!(SdlGamepadAxisEvent, reserved) == 4);
    assert!(offset_of!(SdlGamepadAxisEvent, timestamp) == 8);
    assert!(offset_of!(SdlGamepadAxisEvent, which) == 16);
    assert!(offset_of!(SdlGamepadAxisEvent, axis) == 20);
    assert!(offset_of!(SdlGamepadAxisEvent, value) == 24);

    assert!(size_of::<SdlGamepadButtonEvent>() == 24);
    assert!(align_of::<SdlGamepadButtonEvent>() == 8);
    assert!(offset_of!(SdlGamepadButtonEvent, r#type) == 0);
    assert!(offset_of!(SdlGamepadButtonEvent, reserved) == 4);
    assert!(offset_of!(SdlGamepadButtonEvent, timestamp) == 8);
    assert!(offset_of!(SdlGamepadButtonEvent, which) == 16);
    assert!(offset_of!(SdlGamepadButtonEvent, button) == 20);
    assert!(offset_of!(SdlGamepadButtonEvent, down) == 21);

    assert!(size_of::<SdlGamepadDeviceEvent>() == 24);
    assert!(align_of::<SdlGamepadDeviceEvent>() == 8);
    assert!(offset_of!(SdlGamepadDeviceEvent, r#type) == 0);
    assert!(offset_of!(SdlGamepadDeviceEvent, reserved) == 4);
    assert!(offset_of!(SdlGamepadDeviceEvent, timestamp) == 8);
    assert!(offset_of!(SdlGamepadDeviceEvent, which) == 16);

    assert!(offset_of!(SdlUserEvent, window_id) == 16);
    assert!(offset_of!(SdlUserEvent, code) == 20);
    #[cfg(target_pointer_width = "64")]
    {
        assert!(size_of::<SdlUserEvent>() == 40);
        assert!(align_of::<SdlUserEvent>() == 8);
        assert!(offset_of!(SdlUserEvent, data1) == 24);
        assert!(offset_of!(SdlUserEvent, data2) == 32);
    }

    #[cfg(target_pointer_width = "64")]
    {
        assert!(size_of::<SdlSurface>() == 48);
        assert!(offset_of!(SdlSurface, flags) == 0);
        assert!(offset_of!(SdlSurface, format) == 4);
        assert!(offset_of!(SdlSurface, w) == 8);
        assert!(offset_of!(SdlSurface, h) == 12);
        assert!(offset_of!(SdlSurface, pitch) == 16);
        assert!(offset_of!(SdlSurface, pixels) == 24);
        assert!(offset_of!(SdlSurface, refcount) == 32);
        assert!(offset_of!(SdlSurface, reserved) == 40);
    }
};

/// Resolved SDL3 function-pointer table kept alive by an owned `DynLib` handle.
pub struct Sdl3Api {
    lib: DynLib,
    pub init: unsafe extern "C" fn(flags: u32) -> bool,
    pub init_sub_system: unsafe extern "C" fn(flags: u32) -> bool,
    pub quit_sub_system: unsafe extern "C" fn(flags: u32),
    pub get_version: unsafe extern "C" fn() -> c_int,
    pub get_error: unsafe extern "C" fn() -> *const c_char,
    pub set_hint: unsafe extern "C" fn(name: *const c_char, value: *const c_char) -> bool,
    pub create_window: unsafe extern "C" fn(
        title: *const c_char,
        w: c_int,
        h: c_int,
        flags: u64,
    ) -> *mut SdlWindow,
    pub destroy_window: unsafe extern "C" fn(window: *mut SdlWindow),
    pub show_window: unsafe extern "C" fn(window: *mut SdlWindow) -> bool,
    pub get_window_id: unsafe extern "C" fn(window: *mut SdlWindow) -> u32,
    pub get_window_from_id: unsafe extern "C" fn(id: u32) -> *mut SdlWindow,
    pub get_window_properties: unsafe extern "C" fn(window: *mut SdlWindow) -> u32,
    pub get_pointer_property: unsafe extern "C" fn(
        props: u32,
        name: *const c_char,
        default_value: *mut c_void,
    ) -> *mut c_void,
    pub get_number_property:
        unsafe extern "C" fn(props: u32, name: *const c_char, default_value: i64) -> i64,
    pub get_current_video_driver: unsafe extern "C" fn() -> *const c_char,
    pub poll_event: unsafe extern "C" fn(event: *mut SdlEvent) -> bool,
    pub push_event: unsafe extern "C" fn(event: *mut SdlEvent) -> bool,
    pub register_events: unsafe extern "C" fn(numevents: c_int) -> u32,
    pub open_gamepad: unsafe extern "C" fn(instance_id: u32) -> *mut SdlGamepad,
    pub close_gamepad: unsafe extern "C" fn(gamepad: *mut SdlGamepad),
    pub get_gamepads: unsafe extern "C" fn(count: *mut c_int) -> *mut u32,
    pub free: unsafe extern "C" fn(mem: *mut c_void),
    pub start_text_input: unsafe extern "C" fn(window: *mut SdlWindow) -> bool,
    pub stop_text_input: unsafe extern "C" fn(window: *mut SdlWindow) -> bool,
    pub get_mod_state: unsafe extern "C" fn() -> u16,
    pub get_keyboard_focus: unsafe extern "C" fn() -> *mut SdlWindow,
    pub get_keyboard_state: unsafe extern "C" fn(numkeys: *mut c_int) -> *const bool,
    pub get_window_surface: unsafe extern "C" fn(window: *mut SdlWindow) -> *mut SdlSurface,
    pub update_window_surface: unsafe extern "C" fn(window: *mut SdlWindow) -> bool,
    pub get_window_size_in_pixels:
        unsafe extern "C" fn(window: *mut SdlWindow, w: *mut c_int, h: *mut c_int) -> bool,
    pub get_window_display_scale: unsafe extern "C" fn(window: *mut SdlWindow) -> f32,
    pub get_ticks_ns: unsafe extern "C" fn() -> u64,
    pub set_window_minimum_size:
        unsafe extern "C" fn(window: *mut SdlWindow, min_w: c_int, min_h: c_int) -> bool,
    pub set_window_maximum_size:
        unsafe extern "C" fn(window: *mut SdlWindow, max_w: c_int, max_h: c_int) -> bool,
    pub get_window_flags: unsafe extern "C" fn(window: *mut SdlWindow) -> u64,
    pub lock_surface: unsafe extern "C" fn(surface: *mut SdlSurface) -> bool,
    pub unlock_surface: unsafe extern "C" fn(surface: *mut SdlSurface),
    pub convert_pixels: unsafe extern "C" fn(
        width: c_int,
        height: c_int,
        src_format: u32,
        src: *const c_void,
        src_pitch: c_int,
        dst_format: u32,
        dst: *mut c_void,
        dst_pitch: c_int,
    ) -> bool,
    #[cfg(test)]
    pub text_input_active: unsafe extern "C" fn(window: *mut SdlWindow) -> bool,
    #[cfg(test)]
    pub get_event_description:
        unsafe extern "C" fn(event: *const SdlEvent, buf: *mut c_char, buflen: c_int) -> c_int,
}

/// Decode an SDL3 numeric version (`major * 1_000_000 + minor * 1_000 + micro`) and verify >= 3.2.0.
pub fn validate_sdl_version(version: i32) -> Result<(i32, i32, i32), String> {
    if version < 0 {
        return Err(format!(
            "SDL3 reported invalid negative version {version}; required >= 3.2.0"
        ));
    }
    let major = version / 1_000_000;
    let minor = (version / 1_000) % 1_000;
    let micro = version % 1_000;
    if version < MIN_SDL_VERSION {
        return Err(format!(
            "SDL3 version {major}.{minor}.{micro} (raw {version}) is below required minimum 3.2.0"
        ));
    }
    Ok((major, minor, micro))
}

/// Resolve only inside the configured SDK root and library directory.
/// Allow the usual in-directory SONAME symlink, but reject links escaping
/// either the library directory or the SDK root before executing any library code.
fn open_sdl3_library_confined(
    root: &Path,
    lib_dir: &Path,
    soname: &str,
    label: &str,
) -> Result<DynLib, String> {
    if !root.is_absolute() || !lib_dir.is_absolute() {
        return Err(format!("{label} must be an absolute SDK library directory"));
    }
    let path = lib_dir.join(soname);
    let error = |e: std::io::Error| format!("cannot resolve {} in {label}: {e}", path.display());
    let canon_root = root.canonicalize().map_err(error)?;
    let canon_dir = lib_dir.canonicalize().map_err(error)?;
    let canon_file = path.canonicalize().map_err(error)?;
    if !canon_dir.starts_with(&canon_root) || canon_file.parent() != Some(canon_dir.as_path()) {
        return Err(format!("{} resolves outside {label}", path.display()));
    }
    DynLib::open_path(&canon_file)
        .map_err(|e| format!("failed to load {} from {label}: {e}", path.display()))
}

/// Load the configured SDK without initializing video or any other subsystem.
pub fn load_sdl3() -> Result<DynLib, String> {
    load_library(SDL3_SONAME)
}

fn resolve_sdl3_library_with<F>(
    soname: &str,
    mut env_fn: F,
    native_base: Option<PathBuf>,
) -> Result<DynLib, String>
where
    F: FnMut(&str) -> Option<OsString>,
{
    // SDL itself can redirect all entry points to a different shared library.
    for key in ["SDL3_DYNAMIC_API", "SDL_DYNAMIC_API"] {
        if env_fn(key).is_some_and(|v| !v.is_empty()) {
            return Err(format!("unset {key} to use SDL3 from FORGE_SDL3_DIR"));
        }
    }

    // Explicit FORGE_SDL3_DIR takes precedence and always fails closed (never falls back).
    if let Some(dir) = env_fn("FORGE_SDL3_DIR") {
        let dir = PathBuf::from(dir);
        return open_sdl3_library_confined(&dir, &dir, soname, "FORGE_SDL3_DIR");
    }

    // Otherwise discover the source-built SDL3 SDK strictly from configured SDK roots:
    // 1. Forge's configured native root (`FORGE_NATIVE_ROOT` / `forge.toml` `native_dir`).
    // 2. Broadsword's configured SDK prefix (`BROADSWORD_SDK_PREFIX`, defaulting to
    //    `$HOME/.local/share/broadsword-sdk`).
    // System library directories (e.g. `/usr/lib`) are never searched.
    let mut candidates: Vec<(PathBuf, PathBuf, &'static str)> = Vec::new();
    if let Some(base) = native_base.filter(|p| p.is_absolute()) {
        for sub in SDL3_SDK_SUBDIRS {
            candidates.push((base.clone(), base.join(sub).join("lib"), "Forge native SDK"));
            candidates.push((base.clone(), base.join(sub), "Forge native SDK"));
        }
    }

    let sdk_prefix = match env_fn("BROADSWORD_SDK_PREFIX").filter(|v| !v.is_empty()) {
        Some(raw) => {
            let prefix = PathBuf::from(raw);
            if !prefix.is_absolute() {
                return Err("BROADSWORD_SDK_PREFIX must be an absolute SDK directory".to_string());
            }
            Some((prefix, "BROADSWORD_SDK_PREFIX"))
        }
        None => env_fn("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|h| h.is_absolute())
            .map(|h| (h.join(".local/share/broadsword-sdk"), "Broadsword SDK")),
    };
    if let Some((prefix, label)) = sdk_prefix {
        for sub in SDL3_SDK_SUBDIRS {
            candidates.push((prefix.clone(), prefix.join(sub).join("lib"), label));
        }
    }

    let mut searched = Vec::new();
    for (root, lib_dir, label) in candidates {
        let path = lib_dir.join(soname);
        match path.symlink_metadata() {
            Ok(_) => {
                // Present (file or symlink): enforce confinement and fail closed.
                return open_sdl3_library_confined(&root, &lib_dir, soname, label);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                searched.push(lib_dir.display().to_string());
            }
            Err(err) => {
                return Err(format!(
                    "cannot inspect {} in {label}: {err}",
                    path.display()
                ));
            }
        }
    }

    let detail = if searched.is_empty() {
        String::new()
    } else {
        format!(" (searched: {})", searched.join(", "))
    };
    Err(format!(
        "SDL3 SDK library {soname} not found in configured SDK folders{detail}; \
         set FORGE_SDL3_DIR to the absolute SDL3 SDK directory containing {soname}"
    ))
}

fn load_library(soname: &str) -> Result<DynLib, String> {
    let native_base =
        resolve_from_manifest_or_cwd(NativeLib::Base, option_env!("CARGO_MANIFEST_DIR")).ok();
    let lib = resolve_sdl3_library_with(soname, |k| std::env::var_os(k), native_base)?;
    // SAFETY: SDL_GetVersion takes no arguments and returns an int.
    let get_version: unsafe extern "C" fn() -> c_int =
        unsafe { lib.symbol(c"SDL_GetVersion") }.map_err(|e| e.to_string())?;
    // SAFETY: The library is live and SDL_GetVersion needs no initialization.
    validate_sdl_version(unsafe { get_version() })?;
    Ok(lib)
}

fn load_api_from_soname(soname: &str) -> Result<Sdl3Api, String> {
    let lib = load_library(soname)?;

    macro_rules! resolve {
        ($sym:literal) => {
            // SAFETY: Each symbol signature matches SDL3's stable C ABI (SDL >= 3.2.0).
            unsafe { lib.symbol($sym) }
                .map_err(|e| format!("failed to resolve SDL3 symbol: {e}"))?
        };
    }

    Ok(Sdl3Api {
        init: resolve!(c"SDL_Init"),
        init_sub_system: resolve!(c"SDL_InitSubSystem"),
        quit_sub_system: resolve!(c"SDL_QuitSubSystem"),
        get_version: resolve!(c"SDL_GetVersion"),
        get_error: resolve!(c"SDL_GetError"),
        set_hint: resolve!(c"SDL_SetHint"),
        create_window: resolve!(c"SDL_CreateWindow"),
        destroy_window: resolve!(c"SDL_DestroyWindow"),
        show_window: resolve!(c"SDL_ShowWindow"),
        get_window_id: resolve!(c"SDL_GetWindowID"),
        get_window_from_id: resolve!(c"SDL_GetWindowFromID"),
        get_window_properties: resolve!(c"SDL_GetWindowProperties"),
        get_pointer_property: resolve!(c"SDL_GetPointerProperty"),
        get_number_property: resolve!(c"SDL_GetNumberProperty"),
        get_current_video_driver: resolve!(c"SDL_GetCurrentVideoDriver"),
        poll_event: resolve!(c"SDL_PollEvent"),
        push_event: resolve!(c"SDL_PushEvent"),
        register_events: resolve!(c"SDL_RegisterEvents"),
        open_gamepad: resolve!(c"SDL_OpenGamepad"),
        close_gamepad: resolve!(c"SDL_CloseGamepad"),
        get_gamepads: resolve!(c"SDL_GetGamepads"),
        free: resolve!(c"SDL_free"),
        start_text_input: resolve!(c"SDL_StartTextInput"),
        stop_text_input: resolve!(c"SDL_StopTextInput"),
        get_mod_state: resolve!(c"SDL_GetModState"),
        get_keyboard_focus: resolve!(c"SDL_GetKeyboardFocus"),
        get_keyboard_state: resolve!(c"SDL_GetKeyboardState"),
        get_window_surface: resolve!(c"SDL_GetWindowSurface"),
        update_window_surface: resolve!(c"SDL_UpdateWindowSurface"),
        get_window_size_in_pixels: resolve!(c"SDL_GetWindowSizeInPixels"),
        get_window_display_scale: resolve!(c"SDL_GetWindowDisplayScale"),
        get_ticks_ns: resolve!(c"SDL_GetTicksNS"),
        set_window_minimum_size: resolve!(c"SDL_SetWindowMinimumSize"),
        set_window_maximum_size: resolve!(c"SDL_SetWindowMaximumSize"),
        get_window_flags: resolve!(c"SDL_GetWindowFlags"),
        lock_surface: resolve!(c"SDL_LockSurface"),
        unlock_surface: resolve!(c"SDL_UnlockSurface"),
        convert_pixels: resolve!(c"SDL_ConvertPixels"),
        #[cfg(test)]
        text_input_active: resolve!(c"SDL_TextInputActive"),
        #[cfg(test)]
        get_event_description: resolve!(c"SDL_GetEventDescription"),
        lib,
    })
}

impl Sdl3Api {
    pub fn library_path(&self) -> &Path {
        self.lib.path()
    }

    /// Return SDL3's thread-local last error string.
    pub fn last_error(&self) -> String {
        // SAFETY: `SDL_GetError` always returns a valid NUL-terminated C string.
        let ptr = unsafe { (self.get_error)() };
        if ptr.is_null() {
            return String::new();
        }
        // SAFETY: `ptr` is non-null and NUL-terminated per SDL3 contract.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }

    /// Return the active SDL3 video driver name (e.g. `"wayland"`, `"x11"`, `"dummy"`), if initialized.
    pub fn current_video_driver(&self) -> Option<String> {
        // SAFETY: `SDL_GetCurrentVideoDriver` returns either null or a static NUL-terminated name.
        let ptr = unsafe { (self.get_current_video_driver)() };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Non-null pointer is a static NUL-terminated C string.
        Some(
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned(),
        )
    }
}

/// Process-wide initialized SDL3 video subsystem with enforced single-thread ownership.
pub struct SdlVideoRuntime {
    api: Sdl3Api,
    owner_thread: ThreadId,
    version: (i32, i32, i32),
}

static SDL_VIDEO_RUNTIME: OnceLock<SdlVideoRuntime> = OnceLock::new();
/// SDL subsystem initialization and teardown share process-wide state.
pub static SDL_INIT_LOCK: Mutex<()> = Mutex::new(());

impl SdlVideoRuntime {
    pub fn api(&self) -> Result<&Sdl3Api, String> {
        self.verify_thread()?;
        Ok(&self.api)
    }

    pub fn owner_thread(&self) -> ThreadId {
        self.owner_thread
    }

    pub fn version(&self) -> (i32, i32, i32) {
        self.version
    }

    fn verify_thread(&self) -> Result<(), String> {
        let current = std::thread::current().id();
        if current != self.owner_thread {
            return Err(format!(
                "SDL3 video subsystem is owned by thread {:?}; call from thread {:?} rejected",
                self.owner_thread, current
            ));
        }
        Ok(())
    }
}

/// Initialize SDL3 video once per process and verify the caller is on the owning thread.
pub fn acquire_video_runtime() -> Result<&'static SdlVideoRuntime, String> {
    acquire_video_runtime_with_hint(None)
}

pub(crate) fn acquire_video_runtime_with_hint(
    video_driver_hint: Option<&CStr>,
) -> Result<&'static SdlVideoRuntime, String> {
    if let Some(rt) = SDL_VIDEO_RUNTIME.get() {
        rt.verify_thread()?;
        return Ok(rt);
    }

    let _guard = SDL_INIT_LOCK
        .lock()
        .map_err(|_| "SDL3 video initialization lock poisoned".to_string())?;

    if let Some(rt) = SDL_VIDEO_RUNTIME.get() {
        rt.verify_thread()?;
        return Ok(rt);
    }

    let api = load_api_from_soname(SDL3_SONAME)?;
    // SAFETY: `SDL_GetVersion` has no preconditions.
    let version = validate_sdl_version(unsafe { (api.get_version)() })?;

    if let Some(driver) = video_driver_hint {
        // SAFETY: Both pointers are valid NUL-terminated static C strings.
        unsafe {
            (api.set_hint)(SDL_HINT_VIDEO_DRIVER.as_ptr(), driver.as_ptr());
        }
    } else if std::env::var_os("SDL_VIDEO_DRIVER").is_none_or(|v| v.is_empty())
        && let Ok(legacy) = std::env::var("SDL_VIDEODRIVER")
        && !legacy.is_empty()
        && let Ok(c_driver) = std::ffi::CString::new(legacy)
    {
        // SAFETY: Both pointers are valid NUL-terminated C strings.
        unsafe {
            (api.set_hint)(SDL_HINT_VIDEO_DRIVER.as_ptr(), c_driver.as_ptr());
        }
    }

    // SAFETY: Protected by `SDL_INIT_LOCK`, runs once on the owning thread.
    let ok = unsafe { (api.init)(SDL_INIT_VIDEO) };
    if !ok {
        return Err(format!(
            "SDL_Init(SDL_INIT_VIDEO) failed: {}",
            api.last_error()
        ));
    }

    let runtime = SdlVideoRuntime {
        api,
        owner_thread: std::thread::current().id(),
        version,
    };
    let _ = SDL_VIDEO_RUNTIME.set(runtime);
    let rt = SDL_VIDEO_RUNTIME
        .get()
        .ok_or_else(|| "SDL3 video runtime failed to store in OnceLock".to_string())?;
    rt.verify_thread()?;
    Ok(rt)
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::sync::mpsc;

    type Job = Box<dyn FnOnce(&'static SdlVideoRuntime) + Send>;

    static DISPATCHER: OnceLock<Result<mpsc::Sender<Job>, String>> = OnceLock::new();

    /// Run a closure on the single SDL3 owning thread initialized with `SDL_VIDEO_DRIVER=dummy`.
    ///
    /// Keeps all libtest unit tests on the single SDL owning thread without weakening the
    /// production `owner_thread` check in `acquire_video_runtime()`.
    pub fn on_dummy_sdl_thread<F, R>(f: F) -> R
    where
        F: FnOnce(&'static SdlVideoRuntime) -> R + Send + 'static,
        R: Send + 'static,
    {
        let dispatcher = DISPATCHER
            .get_or_init(|| {
                let (tx, rx) = mpsc::channel::<Job>();
                // Propagate the original loader diagnostic to every libtest caller,
                // even when the owner thread exits before receiving its first job.
                let (ready, init) = mpsc::sync_channel(1);
                std::thread::Builder::new()
                    .name("sdl3-dummy-test-owner".to_string())
                    .spawn(move || {
                        let result = acquire_video_runtime_with_hint(Some(c"dummy"));
                        let _ = ready.send(result.clone().map(|_| ()));
                        if let Ok(rt) = result {
                            while let Ok(job) = rx.recv() {
                                job(rt);
                            }
                        }
                    })
                    .expect("failed to spawn sdl3 dummy test owner thread");
                init.recv()
                    .expect("SDL3 owner exited during initialization")?;
                Ok(tx)
            })
            .as_ref()
            .unwrap_or_else(|e| panic!("failed to initialize SDL3 dummy driver: {e}"));

        let (res_tx, res_rx) = mpsc::sync_channel::<std::thread::Result<R>>(1);
        let job: Job = Box::new(move |rt| {
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert_eq!(
                    rt.api().unwrap().current_video_driver().as_deref(),
                    Some("dummy"),
                    "unit tests must run on SDL_VIDEO_DRIVER=dummy"
                );
                f(rt)
            }));
            let _ = res_tx.send(out);
        });
        dispatcher
            .send(job)
            .expect("sdl3 dummy test owner thread exited unexpectedly");
        match res_rx
            .recv()
            .expect("sdl3 dummy test owner thread exited unexpectedly")
        {
            Ok(val) => val,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    fn drain_all_events(api: &Sdl3Api) {
        let mut ev = SdlEvent::zeroed();
        // SAFETY: `ev` is a valid writable `SdlEvent` on the owning thread.
        while unsafe { (api.poll_event)(&mut ev) } {}
    }

    fn push_and_poll_matching(api: &Sdl3Api, mut ev: SdlEvent) -> SdlEvent {
        drain_all_events(api);
        // SAFETY: `r#type` is the common leading discriminant of `SdlEvent`.
        let want_type = unsafe { ev.r#type };
        // SAFETY: `ev` is initialized with valid C layout on the owning thread.
        let pushed = unsafe { (api.push_event)(&mut ev) };
        assert!(
            pushed,
            "SDL_PushEvent failed for type 0x{want_type:x}: {}",
            api.last_error()
        );
        let mut polled = SdlEvent::zeroed();
        // SAFETY: `polled` is a valid writable `SdlEvent` on the owning thread.
        while unsafe { (api.poll_event)(&mut polled) } {
            // SAFETY: `r#type` is initialized by `SDL_PollEvent`.
            if unsafe { polled.r#type } == want_type {
                return polled;
            }
        }
        panic!("SDL_PollEvent did not return pushed event type 0x{want_type:x}");
    }

    fn describe_event(api: &Sdl3Api, ev: &SdlEvent) -> String {
        let mut buf = [0 as c_char; 512];
        // SAFETY: The event is live and the buffer has the supplied capacity.
        let len = unsafe { (api.get_event_description)(ev, buf.as_mut_ptr(), buf.len() as c_int) };
        assert!(
            len > 0 && (len as usize) < buf.len(),
            "SDL_GetEventDescription returned {len}"
        );
        // SAFETY: SDL writes a NUL-terminated description on success.
        unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn missing_library_returns_clean_err() {
        let err = load_api_from_soname("libSDL3_definitely_missing_test.so.0")
            .err()
            .expect("missing library must return Err");
        assert!(
            err.contains("libSDL3_definitely_missing_test.so.0"),
            "error should name the missing library: {err}"
        );
    }

    #[test]
    fn sdk_discovery_is_confined_and_never_falls_back_to_system() {
        let base = std::env::temp_dir().join(format!(
            "forge-sdl3-discovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();

        // 1. Empty configured SDK roots fail closed and instruct setting FORGE_SDL3_DIR.
        let empty = base.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let err = resolve_sdl3_library_with(
            SDL3_SONAME,
            |k| match k {
                "BROADSWORD_SDK_PREFIX" => Some(empty.as_os_str().to_os_string()),
                _ => None,
            },
            Some(empty.clone()),
        )
        .expect_err("empty SDK folders must not fall back to system libSDL3");
        assert!(err.contains("set FORGE_SDL3_DIR"), "{err}");
        assert!(err.contains(SDL3_SONAME), "{err}");

        // 2. Symlink escaping BROADSWORD_SDK_PREFIX fails closed (never skips to next root).
        let escape_prefix = base.join("escape-sdk");
        let escape_lib = escape_prefix.join("sdl3-3.4.22-linux-x86_64/lib");
        std::fs::create_dir_all(&escape_lib).unwrap();
        let escape_link = escape_lib.join(SDL3_SONAME);
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &escape_link).unwrap();
        let err = resolve_sdl3_library_with(
            SDL3_SONAME,
            |k| match k {
                "BROADSWORD_SDK_PREFIX" => Some(escape_prefix.as_os_str().to_os_string()),
                _ => None,
            },
            None,
        )
        .expect_err("escaping symlink in configured SDK must be rejected");
        assert!(err.contains("resolves outside"), "{err}");

        // 3. Explicit FORGE_SDL3_DIR fails closed even when BROADSWORD_SDK_PREFIX is set.
        let err = resolve_sdl3_library_with(
            SDL3_SONAME,
            |k| match k {
                "FORGE_SDL3_DIR" => Some(empty.as_os_str().to_os_string()),
                "BROADSWORD_SDK_PREFIX" => Some(escape_prefix.as_os_str().to_os_string()),
                _ => None,
            },
            None,
        )
        .expect_err("explicit FORGE_SDL3_DIR must fail closed without falling back");
        assert!(err.contains("FORGE_SDL3_DIR"), "{err}");

        // 4. Relative BROADSWORD_SDK_PREFIX is rejected.
        let err = resolve_sdl3_library_with(
            SDL3_SONAME,
            |k| match k {
                "BROADSWORD_SDK_PREFIX" => Some(OsString::from("relative/sdk")),
                _ => None,
            },
            None,
        )
        .expect_err("relative BROADSWORD_SDK_PREFIX must be rejected");
        assert!(err.contains("absolute SDK"), "{err}");

        // 5. SDL_DYNAMIC_API / SDL3_DYNAMIC_API remain rejected under auto-discovery.
        for key in ["SDL_DYNAMIC_API", "SDL3_DYNAMIC_API"] {
            let err = resolve_sdl3_library_with(
                SDL3_SONAME,
                |k| (k == key).then(|| OsString::from("/tmp/hijack.so")),
                Some(empty.clone()),
            )
            .expect_err("dynamic API redirect must be rejected");
            assert!(err.contains(&format!("unset {key}")), "{err}");
        }

        // 6. Auto-discovery finds and loads the real SDK when present without FORGE_SDL3_DIR.
        if let Some(home) = std::env::var_os("HOME") {
            let default_prefix = PathBuf::from(home).join(".local/share/broadsword-sdk");
            let real_lib = default_prefix.join("sdl3-3.4.22-linux-x86_64/lib");
            if real_lib.join(SDL3_SONAME).exists() {
                let lib = resolve_sdl3_library_with(
                    SDL3_SONAME,
                    |k| match k {
                        "BROADSWORD_SDK_PREFIX" => Some(default_prefix.as_os_str().to_os_string()),
                        _ => None,
                    },
                    None,
                )
                .expect("auto-discovery must load SDL3 from configured SDK prefix");
                assert!(
                    lib.path().starts_with(real_lib.canonicalize().unwrap()),
                    "loaded SDL3 from unexpected path: {}",
                    lib.path().display()
                );
            }
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn version_below_3_2_returns_error_naming_version() {
        let err = validate_sdl_version(3_001_009).unwrap_err();
        assert!(err.contains("3.1.9"), "expected version in error: {err}");
        assert!(
            err.contains("3.2.0"),
            "expected minimum version in error: {err}"
        );

        let err2 = validate_sdl_version(2_030_005).unwrap_err();
        assert!(err2.contains("2.30.5"), "expected version in error: {err2}");

        assert_eq!(validate_sdl_version(3_002_000).unwrap(), (3, 2, 0));
        assert_eq!(validate_sdl_version(3_004_002).unwrap(), (3, 4, 2));
    }

    #[test]
    fn second_thread_access_returns_err() {
        // Ensure runtime is initialized on the dedicated dummy SDL owner thread first.
        let rt = test_support::on_dummy_sdl_thread(|rt| rt);
        assert!(rt.api().err().unwrap().contains("owned by thread"));
        let owner_id = rt.owner_thread();
        assert_ne!(
            std::thread::current().id(),
            owner_id,
            "negative control must execute on a non-owning thread"
        );
        let err = acquire_video_runtime()
            .err()
            .expect("calling acquire_video_runtime from another thread must return Err");
        assert!(
            err.contains("owned by thread"),
            "error should explain thread ownership violation: {err}"
        );
    }

    #[test]
    fn layout_matches_sdl_3_4_22_headers() {
        // LP64 C sizeof, _Alignof and offsetof from release-3.4.22
        // SDL_events.h and SDL_surface.h. SDL_PushEvent just copies bytes.
        macro_rules! layout {
            ($ty:ident, $size:literal, $align:literal; $($field:ident = $offset:literal),+) => {
                assert_eq!(size_of::<$ty>(), $size, stringify!($ty));
                assert_eq!(align_of::<$ty>(), $align, stringify!($ty));
                $(assert_eq!(offset_of!($ty, $field), $offset, stringify!($ty.$field));)+
            };
        }

        layout!(SdlCommonEvent, 16, 8;
            r#type = 0, reserved = 4, timestamp = 8);
        layout!(SdlWindowEvent, 32, 8;
            r#type = 0, reserved = 4, timestamp = 8, window_id = 16, data1 = 20, data2 = 24);
        layout!(SdlKeyboardEvent, 40, 8;
            r#type = 0, reserved = 4, timestamp = 8, window_id = 16, which = 20, scancode = 24,
            key = 28, r#mod = 32, raw = 34, down = 36, repeat = 37);
        layout!(SdlTextInputEvent, 32, 8;
            r#type = 0, reserved = 4, timestamp = 8, window_id = 16, text = 24);
        layout!(SdlMouseMotionEvent, 48, 8;
            r#type = 0, reserved = 4, timestamp = 8, window_id = 16, which = 20, state = 24,
            x = 28, y = 32, xrel = 36, yrel = 40);
        layout!(SdlMouseButtonEvent, 40, 8;
            r#type = 0, reserved = 4, timestamp = 8, window_id = 16, which = 20, button = 24,
            down = 25, clicks = 26, padding = 27, x = 28, y = 32);
        layout!(SdlMouseWheelEvent, 56, 8;
            r#type = 0, reserved = 4, timestamp = 8, window_id = 16, which = 20, x = 24, y = 28,
            direction = 32, mouse_x = 36, mouse_y = 40, integer_x = 44, integer_y = 48);
        layout!(SdlPenProximityEvent, 32, 8;
            r#type = 0, reserved = 4, timestamp = 8, window_id = 16, which = 20, pen_state = 24,
            device_type = 28);
        layout!(SdlPenTouchEvent, 48, 8;
            r#type = 0, reserved = 4, timestamp = 8, window_id = 16, which = 20, pen_state = 24,
            x = 28, y = 32, eraser = 36, down = 37, device_type = 40);
        layout!(SdlPenMotionEvent, 40, 8;
            r#type = 0, reserved = 4, timestamp = 8, window_id = 16, which = 20, pen_state = 24,
            x = 28, y = 32, device_type = 36);
        layout!(SdlPenAxisEvent, 48, 8;
            r#type = 0, reserved = 4, timestamp = 8, window_id = 16, which = 20, pen_state = 24,
            x = 28, y = 32, axis = 36, value = 40, device_type = 44);
        layout!(SdlGamepadAxisEvent, 32, 8;
            r#type = 0, reserved = 4, timestamp = 8, which = 16, axis = 20, value = 24);
        layout!(SdlGamepadButtonEvent, 24, 8;
            r#type = 0, reserved = 4, timestamp = 8, which = 16, button = 20, down = 21);
        layout!(SdlGamepadDeviceEvent, 24, 8;
            r#type = 0, reserved = 4, timestamp = 8, which = 16);
        layout!(SdlUserEvent, 40, 8;
            r#type = 0, reserved = 4, timestamp = 8, window_id = 16, code = 20, data1 = 24,
            data2 = 32);
        layout!(SdlSurface, 48, 8;
            flags = 0, format = 4, w = 8, h = 12, pitch = 16, pixels = 24, refcount = 32,
            reserved = 40);
        layout!(SdlEvent, 128, 8;
            r#type = 0, common = 0, window = 0, key = 0, text = 0, motion = 0, button = 0,
            wheel = 0, gdevice = 0, gaxis = 0, gbutton = 0, pproximity = 0, ptouch = 0,
            pmotion = 0, paxis = 0, user = 0, padding = 0);
    }

    #[test]
    fn push_poll_round_trip_all_declared_event_kinds() {
        test_support::on_dummy_sdl_thread(|rt| {
            let api = rt.api().unwrap();
            drain_all_events(api);
            eprintln!(
                "SDL3 path={} version={:?}",
                api.library_path().display(),
                rt.version()
            );

            // 1. Common / Quit
            let expected = SdlCommonEvent {
                r#type: SDL_EVENT_QUIT,
                reserved: 0,
                timestamp: 111_222_333,
            };
            let mut ev = SdlEvent::zeroed();
            ev.common = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_QUIT`.
            assert_eq!(unsafe { out.common }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_QUIT"), "{desc}");
                assert!(desc.contains("timestamp=111222333"), "{desc}");
            }

            // 2. Window event
            let expected = SdlWindowEvent {
                r#type: SDL_EVENT_WINDOW_CLOSE_REQUESTED,
                reserved: 0,
                timestamp: 222_333_444,
                window_id: 42,
                data1: 1280,
                data2: 720,
            };
            let mut ev = SdlEvent::zeroed();
            ev.window = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_WINDOW_CLOSE_REQUESTED`.
            assert_eq!(unsafe { out.window }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_WINDOW_CLOSE_REQUESTED"), "{desc}");
                assert!(desc.contains("windowid=42"), "{desc}");
                assert!(desc.contains("data1=1280"), "{desc}");
                assert!(desc.contains("data2=720"), "{desc}");
            }

            // 3. Keyboard event
            let expected = SdlKeyboardEvent {
                r#type: SDL_EVENT_KEY_DOWN,
                reserved: 0,
                timestamp: 333_444_555,
                window_id: 43,
                which: 7,
                scancode: 4,
                key: b'a' as u32,
                r#mod: SDL_KMOD_LCTRL | SDL_KMOD_LSHIFT,
                raw: 38,
                down: true,
                repeat: true,
            };
            let mut ev = SdlEvent::zeroed();
            ev.key = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_KEY_DOWN`.
            assert_eq!(unsafe { out.key }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_KEY_DOWN"), "{desc}");
                assert!(desc.contains("windowid=43"), "{desc}");
                assert!(desc.contains("scancode=4"), "{desc}");
                assert!(desc.contains("keycode=97"), "{desc}");
                assert!(desc.contains("mod=0x41"), "{desc}");
                assert!(desc.contains("state=pressed"), "{desc}");
                assert!(desc.contains("repeat=true"), "{desc}");
            }

            // 4. Text input event
            let text = CString::new("Hello!").unwrap();
            let mut ev = SdlEvent::zeroed();
            ev.text = SdlTextInputEvent {
                r#type: SDL_EVENT_TEXT_INPUT,
                reserved: 0,
                timestamp: 444_555_666,
                window_id: 44,
                text: text.as_ptr(),
            };
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_TEXT_INPUT`.
            let polled_text = unsafe { out.text };
            assert_eq!(polled_text.r#type, SDL_EVENT_TEXT_INPUT);
            assert_eq!(polled_text.timestamp, 444_555_666);
            assert_eq!(polled_text.window_id, 44);
            assert!(!polled_text.text.is_null());
            // SAFETY: `polled_text.text` was checked non-null and points to a NUL-terminated C string.
            let decoded_text = unsafe { CStr::from_ptr(polled_text.text) }
                .to_str()
                .unwrap();
            assert_eq!(decoded_text, "Hello!");
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_TEXT_INPUT"), "{desc}");
                assert!(desc.contains("text='Hello!'"), "{desc}");
            }

            // 5. Mouse motion event
            let expected = SdlMouseMotionEvent {
                r#type: SDL_EVENT_MOUSE_MOTION,
                reserved: 0,
                timestamp: 555_666_777,
                window_id: 45,
                which: 2,
                state: SDL_BUTTON_LMASK | SDL_BUTTON_RMASK,
                x: 123.5,
                y: 456.25,
                xrel: -4.5,
                yrel: 8.25,
            };
            let mut ev = SdlEvent::zeroed();
            ev.motion = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_MOUSE_MOTION`.
            assert_eq!(unsafe { out.motion }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_MOUSE_MOTION"), "{desc}");
                assert!(desc.contains("windowid=45"), "{desc}");
                assert!(desc.contains("state=5"), "{desc}");
                assert!(desc.contains("x=123.5"), "{desc}");
                assert!(desc.contains("y=456.25"), "{desc}");
            }

            // 6. Mouse button event
            let expected = SdlMouseButtonEvent {
                r#type: SDL_EVENT_MOUSE_BUTTON_DOWN,
                reserved: 0,
                timestamp: 666_777_888,
                window_id: 46,
                which: 3,
                button: SDL_BUTTON_RIGHT,
                down: true,
                clicks: 2,
                padding: 0,
                x: 320.0,
                y: 240.0,
            };
            let mut ev = SdlEvent::zeroed();
            ev.button = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_MOUSE_BUTTON_DOWN`.
            assert_eq!(unsafe { out.button }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_MOUSE_BUTTON_DOWN"), "{desc}");
                assert!(desc.contains("button=3"), "{desc}");
                assert!(desc.contains("state=pressed"), "{desc}");
                assert!(desc.contains("clicks=2"), "{desc}");
            }

            // 7. Mouse wheel event
            let expected = SdlMouseWheelEvent {
                r#type: SDL_EVENT_MOUSE_WHEEL,
                reserved: 0,
                timestamp: 777_888_999,
                window_id: 47,
                which: 4,
                x: -1.5,
                y: 2.5,
                direction: SDL_MOUSEWHEEL_FLIPPED,
                mouse_x: 100.0,
                mouse_y: 200.0,
                integer_x: -1,
                integer_y: 2,
            };
            let mut ev = SdlEvent::zeroed();
            ev.wheel = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_MOUSE_WHEEL`.
            assert_eq!(unsafe { out.wheel }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_MOUSE_WHEEL"), "{desc}");
                assert!(desc.contains("y=2.5"), "{desc}");
                assert!(desc.contains("integer_y=2"), "{desc}");
                assert!(desc.contains("direction=flipped"), "{desc}");
            }

            // 8. Pen proximity event
            let expected = SdlPenProximityEvent {
                r#type: SDL_EVENT_PEN_PROXIMITY_IN,
                reserved: 0,
                timestamp: 888_999_000,
                window_id: 48,
                which: 99,
                pen_state: 0,
                device_type: 0,
            };
            let mut ev = SdlEvent::zeroed();
            ev.pproximity = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_PEN_PROXIMITY_IN`.
            assert_eq!(unsafe { out.pproximity }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_PEN_PROXIMITY_IN"), "{desc}");
                assert!(desc.contains("windowid=48"), "{desc}");
                assert!(desc.contains("which=99"), "{desc}");
            }

            // 9. Pen touch event
            let expected = SdlPenTouchEvent {
                r#type: SDL_EVENT_PEN_DOWN,
                reserved: 0,
                timestamp: 888_999_111,
                window_id: 49,
                which: 100,
                pen_state: SDL_PEN_INPUT_DOWN,
                x: 55.5,
                y: 66.25,
                eraser: true,
                down: true,
                device_type: 0,
            };
            let mut ev = SdlEvent::zeroed();
            ev.ptouch = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_PEN_DOWN`.
            assert_eq!(unsafe { out.ptouch }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_PEN_DOWN"), "{desc}");
                assert!(desc.contains("pen_state=1"), "{desc}");
                assert!(desc.contains("x=55.5"), "{desc}");
                assert!(desc.contains("y=66.25"), "{desc}");
                assert!(desc.contains("eraser=yes"), "{desc}");
                assert!(desc.contains("state=down"), "{desc}");
            }

            // 10. Pen motion event
            let expected = SdlPenMotionEvent {
                r#type: SDL_EVENT_PEN_MOTION,
                reserved: 0,
                timestamp: 888_999_222,
                window_id: 50,
                which: 101,
                pen_state: SDL_PEN_INPUT_DOWN,
                x: 77.5,
                y: 88.25,
                device_type: 0,
            };
            let mut ev = SdlEvent::zeroed();
            ev.pmotion = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_PEN_MOTION`.
            assert_eq!(unsafe { out.pmotion }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_PEN_MOTION"), "{desc}");
                assert!(desc.contains("pen_state=1"), "{desc}");
                assert!(desc.contains("x=77.5"), "{desc}");
                assert!(desc.contains("y=88.25"), "{desc}");
            }

            // 11. Pen axis event
            let expected = SdlPenAxisEvent {
                r#type: SDL_EVENT_PEN_AXIS,
                reserved: 0,
                timestamp: 888_999_333,
                window_id: 51,
                which: 102,
                pen_state: SDL_PEN_INPUT_DOWN,
                x: 99.5,
                y: 111.25,
                axis: SDL_PEN_AXIS_PRESSURE,
                value: 0.625,
                device_type: 0,
            };
            let mut ev = SdlEvent::zeroed();
            ev.paxis = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_PEN_AXIS`.
            assert_eq!(unsafe { out.paxis }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_PEN_AXIS"), "{desc}");
                assert!(desc.contains("axis=PRESSURE"), "{desc}");
                assert!(desc.contains("value=0.625"), "{desc}");
            }

            // 12. Pen rotation axis event
            let expected = SdlPenAxisEvent {
                r#type: SDL_EVENT_PEN_AXIS,
                reserved: 0,
                timestamp: 888_999_444,
                window_id: 51,
                which: 102,
                pen_state: SDL_PEN_INPUT_DOWN,
                x: 99.5,
                y: 111.25,
                axis: SDL_PEN_AXIS_ROTATION,
                value: -90.0,
                device_type: 0,
            };
            let mut ev = SdlEvent::zeroed();
            ev.paxis = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_PEN_AXIS`.
            assert_eq!(unsafe { out.paxis }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_PEN_AXIS"), "{desc}");
                assert!(desc.contains("axis=ROTATION"), "{desc}");
            }

            // 13. Gamepad axis event
            let expected = SdlGamepadAxisEvent {
                r#type: SDL_EVENT_GAMEPAD_AXIS_MOTION,
                reserved: 0,
                timestamp: 999_000_111,
                which: 12,
                axis: SDL_GAMEPAD_AXIS_LEFTX,
                padding1: 0,
                padding2: 0,
                padding3: 0,
                value: -16384,
                padding4: 0,
            };
            let mut ev = SdlEvent::zeroed();
            ev.gaxis = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_GAMEPAD_AXIS_MOTION`.
            assert_eq!(unsafe { out.gaxis }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_GAMEPAD_AXIS_MOTION"), "{desc}");
                assert!(desc.contains("which=12"), "{desc}");
                assert!(desc.contains("value=-16384"), "{desc}");
            }

            // 14. Gamepad button event
            let expected = SdlGamepadButtonEvent {
                r#type: SDL_EVENT_GAMEPAD_BUTTON_DOWN,
                reserved: 0,
                timestamp: 999_000_222,
                which: 12,
                button: SDL_GAMEPAD_BUTTON_SOUTH,
                down: true,
                padding1: 0,
                padding2: 0,
            };
            let mut ev = SdlEvent::zeroed();
            ev.gbutton = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_GAMEPAD_BUTTON_DOWN`.
            assert_eq!(unsafe { out.gbutton }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_GAMEPAD_BUTTON_DOWN"), "{desc}");
                assert!(desc.contains("which=12"), "{desc}");
                assert!(desc.contains("state=pressed"), "{desc}");
            }

            // 15. Gamepad device event
            let expected = SdlGamepadDeviceEvent {
                r#type: SDL_EVENT_GAMEPAD_ADDED,
                reserved: 0,
                timestamp: 999_000_333,
                which: 12,
            };
            let mut ev = SdlEvent::zeroed();
            ev.gdevice = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_GAMEPAD_ADDED`.
            assert_eq!(unsafe { out.gdevice }, expected);
            {
                let desc = describe_event(api, &out);
                assert!(desc.contains("SDL_EVENT_GAMEPAD_ADDED"), "{desc}");
                assert!(desc.contains("which=12"), "{desc}");
            }

            // 16. User event
            let expected = SdlUserEvent {
                r#type: SDL_EVENT_USER,
                reserved: 0,
                timestamp: 999_000_444,
                window_id: 52,
                code: 77,
                data1: std::ptr::null_mut(),
                data2: std::ptr::null_mut(),
            };
            let mut ev = SdlEvent::zeroed();
            ev.user = expected;
            let out = push_and_poll_matching(api, ev);
            // SAFETY: `push_and_poll_matching` verified `out.r#type == SDL_EVENT_USER`.
            assert_eq!(unsafe { out.user }, expected);
        });
    }
}

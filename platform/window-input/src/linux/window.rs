//! Linux `DesktopWindow` implementation backed by dynamically loaded SDL3.

use super::keymap::{VK_CONTROL, VK_MENU, VK_SHIFT, sdl_key_to_vk, vk_to_scancodes};
use super::sdl3::{
    SDL_BUTTON_LEFT, SDL_BUTTON_LMASK, SDL_BUTTON_MIDDLE, SDL_BUTTON_MMASK, SDL_BUTTON_RIGHT,
    SDL_BUTTON_RMASK, SDL_EVENT_KEY_DOWN, SDL_EVENT_KEY_UP, SDL_EVENT_MOUSE_BUTTON_DOWN,
    SDL_EVENT_MOUSE_BUTTON_UP, SDL_EVENT_MOUSE_MOTION, SDL_EVENT_MOUSE_WHEEL, SDL_EVENT_PEN_AXIS,
    SDL_EVENT_PEN_DOWN, SDL_EVENT_PEN_MOTION, SDL_EVENT_PEN_PROXIMITY_IN,
    SDL_EVENT_PEN_PROXIMITY_OUT, SDL_EVENT_PEN_UP, SDL_EVENT_QUIT, SDL_EVENT_TEXT_INPUT,
    SDL_EVENT_WINDOW_CLOSE_REQUESTED, SDL_EVENT_WINDOW_FOCUS_LOST, SDL_HINT_PEN_MOUSE_EVENTS,
    SDL_KMOD_ALT, SDL_KMOD_CTRL, SDL_KMOD_SHIFT, SDL_MOUSEWHEEL_FLIPPED, SDL_PEN_AXIS_PRESSURE,
    SDL_PEN_AXIS_XTILT, SDL_PEN_AXIS_YTILT, SDL_PEN_INPUT_DOWN, SDL_PEN_MOUSEID,
    SDL_PIXELFORMAT_ABGR8888, SDL_PIXELFORMAT_ARGB8888, SDL_PIXELFORMAT_BGRA32,
    SDL_PIXELFORMAT_BGRA8888, SDL_PIXELFORMAT_BGRX8888, SDL_PIXELFORMAT_RGBA8888,
    SDL_PIXELFORMAT_RGBX8888, SDL_PIXELFORMAT_UNKNOWN, SDL_PIXELFORMAT_XBGR8888,
    SDL_PIXELFORMAT_XRGB8888, SDL_PROP_WINDOW_WAYLAND_DISPLAY_POINTER,
    SDL_PROP_WINDOW_WAYLAND_SURFACE_POINTER, SDL_PROP_WINDOW_X11_DISPLAY_POINTER,
    SDL_PROP_WINDOW_X11_SCREEN_NUMBER, SDL_PROP_WINDOW_X11_WINDOW_NUMBER, SDL_SURFACE_LOCK_NEEDED,
    SDL_WINDOW_HIDDEN, SDL_WINDOW_MINIMIZED, Sdl3Api, SdlEvent, SdlSurface, SdlVideoRuntime,
    SdlWindow, acquire_video_runtime,
};
use crate::desktop::{DesktopEvent, DesktopPlacement, DesktopWindowOptions, NativeWindowHandle};
use crate::events::MouseButton;
use crate::latency::{Clock, QpcClock};
use crate::pen::{PenPhase, PenSample, PenTimeSource};
use core::ffi::{CStr, c_int};
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::CString;
use std::marker::PhantomData;
use std::ptr::{NonNull, null_mut};

#[derive(Clone, Copy, Debug)]
struct PenTrackState {
    down: bool,
    pressure: f32,
    tilt_x: i16,
    tilt_y: i16,
}

impl Default for PenTrackState {
    fn default() -> Self {
        Self {
            down: false,
            pressure: 1.0,
            tilt_x: 0,
            tilt_y: 0,
        }
    }
}

/// Linux SDL3 implementation of `window_input::desktop::DesktopWindow`.
///
/// Must stay on the thread that initialized the SDL3 video subsystem (`!Send`, `!Sync`).
pub struct LinuxDesktopWindow {
    rt: &'static SdlVideoRuntime,
    window: NonNull<SdlWindow>,
    window_id: u32,
    width: usize,
    height: usize,
    clock: QpcClock,
    sdl_origin_ns: u64,
    close_requested: bool,
    direct_pen: Cell<bool>,
    text_input_active: Cell<bool>,
    gpu_surface_created: Cell<bool>,
    pens: HashMap<u32, PenTrackState>,
    _not_send: PhantomData<*const ()>,
}

struct SurfaceLockGuard<'a> {
    api: &'a Sdl3Api,
    surface: *mut SdlSurface,
    locked: bool,
}

impl Drop for SurfaceLockGuard<'_> {
    fn drop(&mut self) {
        if self.locked {
            // SAFETY: `self.surface` was locked by `SDL_LockSurface` on this thread.
            unsafe {
                (self.api.unlock_surface)(self.surface);
            }
        }
    }
}

impl LinuxDesktopWindow {
    pub fn open(
        title: &str,
        width: usize,
        height: usize,
        placement: DesktopPlacement,
        _opts: DesktopWindowOptions,
    ) -> Result<Self, String> {
        if width == 0 || height == 0 || width > i32::MAX as usize || height > i32::MAX as usize {
            return Err(format!("window size {width}x{height} is invalid"));
        }
        // Decision D3(a): OffScreen cannot be implemented reliably on Wayland; Studio maps it to
        // a headless host instead.
        if placement == DesktopPlacement::OffScreen {
            return Err("OffScreen is unsupported on Linux; use a headless host".to_string());
        }
        let c_title =
            CString::new(title).map_err(|_| "window title contains interior NUL".to_string())?;
        let rt = acquire_video_runtime()?;
        Self::open_with_runtime(rt, &c_title, width, height, placement)
    }

    pub(crate) fn open_with_runtime(
        rt: &'static SdlVideoRuntime,
        c_title: &CStr,
        width: usize,
        height: usize,
        placement: DesktopPlacement,
    ) -> Result<Self, String> {
        let api = &rt.api;

        // Wayland cannot start a window minimised; `Minimised` maps to `SDL_WINDOW_HIDDEN`.
        // `Normal` creates a fixed-size non-HiDPI window (D7).
        let flags = match placement {
            DesktopPlacement::Normal => 0,
            DesktopPlacement::Minimised => SDL_WINDOW_HIDDEN,
            DesktopPlacement::OffScreen => {
                return Err("OffScreen is unsupported on Linux; use a headless host".to_string());
            }
        };

        // SAFETY: `c_title` is NUL-terminated and we are on the SDL video owning thread.
        let raw_window = unsafe {
            (api.create_window)(c_title.as_ptr(), width as c_int, height as c_int, flags)
        };
        let window = NonNull::new(raw_window)
            .ok_or_else(|| format!("SDL_CreateWindow failed: {}", api.last_error()))?;

        if placement == DesktopPlacement::Normal {
            // Request fixed size (min == max == width x height). Note R11: tiling compositors may
            // still override this hint; swapchains must follow actual pixel size.
            // SAFETY: `window` is a valid live SDL_Window owned by this thread.
            unsafe {
                let _ =
                    (api.set_window_minimum_size)(window.as_ptr(), width as c_int, height as c_int);
                let _ =
                    (api.set_window_maximum_size)(window.as_ptr(), width as c_int, height as c_int);
                let _ = (api.show_window)(window.as_ptr());
            }
        }

        // SAFETY: `window` is a valid live SDL_Window.
        let window_id = unsafe { (api.get_window_id)(window.as_ptr()) };
        if window_id == 0 {
            // SAFETY: Clean up created window on error before returning.
            unsafe {
                (api.destroy_window)(window.as_ptr());
            }
            return Err(format!("SDL_GetWindowID failed: {}", api.last_error()));
        }

        let clock = QpcClock::new();
        // SAFETY: `SDL_GetTicksNS` has no pointer preconditions.
        let sdl_origin_ns = unsafe { (api.get_ticks_ns)() };

        Ok(Self {
            rt,
            window,
            window_id,
            width,
            height,
            clock,
            sdl_origin_ns,
            close_requested: false,
            direct_pen: Cell::new(false),
            text_input_active: Cell::new(false),
            gpu_surface_created: Cell::new(false),
            pens: HashMap::new(),
            _not_send: PhantomData,
        })
    }

    /// Win32 HWND (always `0` on Linux; use [`Self::native_handle`] instead).
    pub fn hwnd(&self) -> isize {
        0
    }

    /// Win32 HINSTANCE (always `0` on Linux; use [`Self::native_handle`] instead).
    pub fn hinstance(&self) -> isize {
        0
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Return the native Wayland or Xlib handles for GPU surface creation.
    pub fn native_handle(&self) -> NativeWindowHandle {
        let api = &self.rt.api;
        // SAFETY: `self.window` is a live SDL_Window owned by this thread.
        let props = unsafe { (api.get_window_properties)(self.window.as_ptr()) };
        match self.backend_name() {
            "wayland" => {
                // SAFETY: `props` is a valid SDL_PropertiesID and property names are static C strings.
                let (display, surface) = unsafe {
                    (
                        (api.get_pointer_property)(
                            props,
                            SDL_PROP_WINDOW_WAYLAND_DISPLAY_POINTER.as_ptr(),
                            null_mut(),
                        ),
                        (api.get_pointer_property)(
                            props,
                            SDL_PROP_WINDOW_WAYLAND_SURFACE_POINTER.as_ptr(),
                            null_mut(),
                        ),
                    )
                };
                NativeWindowHandle::Wayland { display, surface }
            }
            "x11" => {
                // SAFETY: `props` is a valid SDL_PropertiesID and property names are static C strings.
                let (display, window, screen) = unsafe {
                    (
                        (api.get_pointer_property)(
                            props,
                            SDL_PROP_WINDOW_X11_DISPLAY_POINTER.as_ptr(),
                            null_mut(),
                        ),
                        (api.get_number_property)(
                            props,
                            SDL_PROP_WINDOW_X11_WINDOW_NUMBER.as_ptr(),
                            0,
                        ) as u64,
                        (api.get_number_property)(
                            props,
                            SDL_PROP_WINDOW_X11_SCREEN_NUMBER.as_ptr(),
                            0,
                        ) as i32,
                    )
                };
                NativeWindowHandle::Xlib {
                    display,
                    window,
                    screen,
                }
            }
            _ => NativeWindowHandle::Wayland {
                display: null_mut(),
                surface: null_mut(),
            },
        }
    }

    /// Return the active windowing backend name (`"wayland"`, `"x11"`, or `"dummy"` in headless tests).
    pub fn backend_name(&self) -> &'static str {
        match self.rt.api.current_video_driver().as_deref() {
            Some("wayland") => "wayland",
            Some("x11") => "x11",
            Some("dummy") => "dummy",
            _ => "sdl3",
        }
    }

    /// Enable or disable SDL3 text input (`SDL_StartTextInput` / `SDL_StopTextInput`) for `Char` events.
    pub fn set_text_input(&self, enabled: bool) {
        if self.text_input_active.get() == enabled {
            return;
        }
        let api = &self.rt.api;
        // SAFETY: `self.window` is a valid live SDL_Window owned by this thread.
        let ok = unsafe {
            if enabled {
                (api.start_text_input)(self.window.as_ptr())
            } else {
                (api.stop_text_input)(self.window.as_ptr())
            }
        };
        if ok {
            self.text_input_active.set(enabled);
        }
    }

    /// Record that a GPU swapchain (`wgpu::Surface`) has been created for this window, permanently
    /// disabling SDL software `present_bgra` to prevent competing surface buffer attachments (R9).
    pub fn mark_gpu_surface_created(&self) {
        self.gpu_surface_created.set(true);
    }

    /// Suppress SDL pen-to-mouse event promotion, mirroring Win32 direct-pen capture.
    pub fn enable_direct_pen(&self) {
        self.direct_pen.set(true);
        // SAFETY: Both pointers are static NUL-terminated C strings.
        unsafe {
            let _ = (self.rt.api.set_hint)(SDL_HINT_PEN_MOUSE_EVENTS.as_ptr(), c"0".as_ptr());
        }
    }

    pub fn clock(&self) -> &QpcClock {
        &self.clock
    }

    pub fn close_requested(&self) -> bool {
        self.close_requested
    }

    pub fn cancel_close(&mut self) {
        self.close_requested = false;
    }

    /// True while this window has keyboard focus and the specified Win32 VK is held down.
    pub fn is_foreground_key_down(&self, vk: i32) -> bool {
        let api = &self.rt.api;
        // SAFETY: `SDL_GetKeyboardFocus` has no pointer preconditions and runs on the owning thread.
        if unsafe { (api.get_keyboard_focus)() } != self.window.as_ptr() {
            return false;
        }
        if vk < 0 {
            return false;
        }
        match vk as usize {
            VK_MENU => {
                // SAFETY: `SDL_GetModState` has no pointer preconditions.
                (unsafe { (api.get_mod_state)() } & SDL_KMOD_ALT) != 0
            }
            VK_SHIFT => {
                // SAFETY: `SDL_GetModState` has no pointer preconditions.
                (unsafe { (api.get_mod_state)() } & SDL_KMOD_SHIFT) != 0
            }
            VK_CONTROL => {
                // SAFETY: `SDL_GetModState` has no pointer preconditions.
                (unsafe { (api.get_mod_state)() } & SDL_KMOD_CTRL) != 0
            }
            _ => {
                let scancodes = vk_to_scancodes(vk);
                if scancodes.is_empty() {
                    return false;
                }
                let mut numkeys: c_int = 0;
                // SAFETY: `numkeys` is a valid writable out-pointer; returned slice is SDL-owned
                // and valid on this thread until the next event pump.
                let state = unsafe { (api.get_keyboard_state)(&mut numkeys) };
                if state.is_null() || numkeys <= 0 {
                    return false;
                }
                let len = numkeys as usize;
                scancodes.iter().any(|&sc| {
                    let idx = sc as usize;
                    // SAFETY: `idx < len` and `state` points to `len` valid `bool` values.
                    idx < len && unsafe { *state.add(idx) }
                })
            }
        }
    }

    /// Map an SDL nanosecond timestamp onto this window's `QpcClock` microsecond origin.
    fn map_event_timestamp_us(&self, event_ns: u64, dispatch_us: u64) -> Option<u64> {
        if event_ns == 0 {
            return None;
        }
        let delta_ns = event_ns.checked_sub(self.sdl_origin_ns)?;
        let us = delta_ns / 1_000;
        (us <= dispatch_us).then_some(us)
    }

    fn event_or_dispatch_us(&self, event_ns: u64) -> (u64, PenTimeSource) {
        let dispatch_us = self.clock.now_us();
        match self.map_event_timestamp_us(event_ns, dispatch_us) {
            Some(us) => (us, PenTimeSource::PointerQpc),
            None => (dispatch_us, PenTimeSource::DispatchQpc),
        }
    }

    pub fn pump_events(&mut self) -> Vec<DesktopEvent> {
        let mut out = Vec::new();
        let mut ev = SdlEvent::zeroed();
        let api = &self.rt.api;

        // SAFETY: `ev` is a valid writable `SdlEvent` on the SDL owning thread.
        while unsafe { (api.poll_event)(&mut ev) } {
            self.translate_event(&ev, &mut out);
        }
        out
    }

    fn translate_event(&mut self, ev: &SdlEvent, out: &mut Vec<DesktopEvent>) {
        // SAFETY: `r#type` is the leading `u32` tag common to every union variant.
        let etype = unsafe { ev.r#type };
        match etype {
            SDL_EVENT_QUIT => {
                self.close_requested = true;
                out.push(DesktopEvent::Close);
            }
            SDL_EVENT_WINDOW_CLOSE_REQUESTED => {
                // SAFETY: `etype` verified as a window event.
                let w = unsafe { ev.window };
                if w.window_id == self.window_id {
                    self.close_requested = true;
                    out.push(DesktopEvent::Close);
                }
            }
            SDL_EVENT_WINDOW_FOCUS_LOST => {
                // SAFETY: `etype` verified as a window event.
                let w = unsafe { ev.window };
                if w.window_id == self.window_id {
                    out.push(DesktopEvent::KillFocus);
                }
            }
            SDL_EVENT_KEY_DOWN => {
                // SAFETY: `etype` verified as `SDL_EVENT_KEY_DOWN`.
                let k = unsafe { ev.key };
                if k.window_id == self.window_id
                    && let Some(vk) = sdl_key_to_vk(k.scancode, k.key)
                {
                    let (t0_us, _) = self.event_or_dispatch_us(k.timestamp);
                    out.push(DesktopEvent::KeyDown {
                        vk,
                        is_repeat: k.repeat,
                        ctrl: (k.r#mod & SDL_KMOD_CTRL) != 0,
                        shift: (k.r#mod & SDL_KMOD_SHIFT) != 0,
                        t0_us,
                    });
                }
            }
            SDL_EVENT_KEY_UP => {
                // SAFETY: `etype` verified as `SDL_EVENT_KEY_UP`.
                let k = unsafe { ev.key };
                if k.window_id == self.window_id
                    && let Some(vk) = sdl_key_to_vk(k.scancode, k.key)
                {
                    out.push(DesktopEvent::KeyUp { vk });
                }
            }
            SDL_EVENT_TEXT_INPUT => {
                // SAFETY: `etype` verified as `SDL_EVENT_TEXT_INPUT`.
                let t = unsafe { ev.text };
                if t.window_id == self.window_id && !t.text.is_null() {
                    // SAFETY: SDL3 guarantees `text` is a valid NUL-terminated UTF-8 string
                    // until the next event poll.
                    if let Ok(s) = unsafe { CStr::from_ptr(t.text) }.to_str() {
                        // Decision D6: preserve Win32 printable ASCII filter (0x20..=0x7E).
                        for ch in s.chars() {
                            if ch.is_ascii() && (0x20..=0x7E).contains(&(ch as u32)) {
                                out.push(DesktopEvent::Char(ch));
                            }
                        }
                    }
                }
            }
            SDL_EVENT_MOUSE_MOTION => {
                // SAFETY: `etype` verified as `SDL_EVENT_MOUSE_MOTION`.
                let m = unsafe { ev.motion };
                if m.window_id == self.window_id
                    && !(self.direct_pen.get() && m.which == SDL_PEN_MOUSEID)
                {
                    let (t0_us, _) = self.event_or_dispatch_us(m.timestamp);
                    // SAFETY: `SDL_GetModState` has no pointer preconditions.
                    let shift = (unsafe { (self.rt.api.get_mod_state)() } & SDL_KMOD_SHIFT) != 0;
                    out.push(DesktopEvent::MouseMove {
                        x: m.x.round() as i32,
                        y: m.y.round() as i32,
                        lbutton: (m.state & SDL_BUTTON_LMASK) != 0,
                        rbutton: (m.state & SDL_BUTTON_RMASK) != 0,
                        mbutton: (m.state & SDL_BUTTON_MMASK) != 0,
                        shift,
                        t0_us,
                    });
                }
            }
            SDL_EVENT_MOUSE_BUTTON_DOWN | SDL_EVENT_MOUSE_BUTTON_UP => {
                // SAFETY: `etype` verified as a mouse button event.
                let b = unsafe { ev.button };
                if b.window_id == self.window_id
                    && !(self.direct_pen.get() && b.which == SDL_PEN_MOUSEID)
                {
                    let button = match b.button {
                        SDL_BUTTON_LEFT => Some(MouseButton::Left),
                        SDL_BUTTON_MIDDLE => Some(MouseButton::Middle),
                        SDL_BUTTON_RIGHT => Some(MouseButton::Right),
                        _ => None,
                    };
                    if let Some(button) = button {
                        let (t0_us, _) = self.event_or_dispatch_us(b.timestamp);
                        // SAFETY: `SDL_GetModState` has no pointer preconditions.
                        let shift =
                            (unsafe { (self.rt.api.get_mod_state)() } & SDL_KMOD_SHIFT) != 0;
                        out.push(DesktopEvent::MouseButton {
                            button,
                            down: etype == SDL_EVENT_MOUSE_BUTTON_DOWN,
                            x: b.x.round() as i32,
                            y: b.y.round() as i32,
                            shift,
                            t0_us,
                        });
                    }
                }
            }
            SDL_EVENT_MOUSE_WHEEL => {
                // SAFETY: `etype` verified as `SDL_EVENT_MOUSE_WHEEL`.
                let w = unsafe { ev.wheel };
                if w.window_id == self.window_id {
                    let y = if w.direction == SDL_MOUSEWHEEL_FLIPPED {
                        -w.y
                    } else {
                        w.y
                    };
                    let delta = (y * 120.0).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
                    if delta != 0 {
                        out.push(DesktopEvent::MouseWheel { delta });
                    }
                }
            }
            SDL_EVENT_PEN_PROXIMITY_IN => {
                // SAFETY: `etype` verified as `SDL_EVENT_PEN_PROXIMITY_IN`.
                let p = unsafe { ev.pproximity };
                if p.window_id == self.window_id {
                    self.pens.entry(p.which).or_default();
                }
            }
            SDL_EVENT_PEN_PROXIMITY_OUT => {
                // SAFETY: `etype` verified as `SDL_EVENT_PEN_PROXIMITY_OUT`.
                let p = unsafe { ev.pproximity };
                if p.window_id == self.window_id
                    && let Some(prev) = self.pens.remove(&p.which)
                    && prev.down
                {
                    let (t0_us, source) = self.event_or_dispatch_us(p.timestamp);
                    out.push(DesktopEvent::Pen(PenSample {
                        id: p.which,
                        phase: PenPhase::Cancel,
                        x: 0,
                        y: 0,
                        pressure: 0.0,
                        tilt_x: 0,
                        tilt_y: 0,
                        t0_us,
                        source,
                    }));
                }
            }
            SDL_EVENT_PEN_AXIS => {
                // SAFETY: `etype` verified as `SDL_EVENT_PEN_AXIS`.
                let a = unsafe { ev.paxis };
                if a.window_id == self.window_id {
                    let state = self.pens.entry(a.which).or_default();
                    match a.axis {
                        SDL_PEN_AXIS_PRESSURE if a.value.is_finite() => {
                            state.pressure = a.value.clamp(0.0, 1.0);
                        }
                        SDL_PEN_AXIS_XTILT if a.value.is_finite() => {
                            state.tilt_x = a.value.round().clamp(-90.0, 90.0) as i16;
                        }
                        SDL_PEN_AXIS_YTILT if a.value.is_finite() => {
                            state.tilt_y = a.value.round().clamp(-90.0, 90.0) as i16;
                        }
                        _ => {}
                    }
                    let in_contact = (a.pen_state & SDL_PEN_INPUT_DOWN) != 0 || state.down;
                    if in_contact {
                        let sample_state = *state;
                        let (t0_us, source) = self.event_or_dispatch_us(a.timestamp);
                        out.push(DesktopEvent::Pen(PenSample {
                            id: a.which,
                            phase: PenPhase::Move,
                            x: a.x.round() as i32,
                            y: a.y.round() as i32,
                            pressure: sample_state.pressure,
                            tilt_x: sample_state.tilt_x,
                            tilt_y: sample_state.tilt_y,
                            t0_us,
                            source,
                        }));
                    }
                }
            }
            SDL_EVENT_PEN_DOWN => {
                // SAFETY: `etype` verified as `SDL_EVENT_PEN_DOWN`.
                let p = unsafe { ev.ptouch };
                if p.window_id == self.window_id {
                    let state = self.pens.entry(p.which).or_default();
                    state.down = true;
                    let sample_state = *state;
                    let (t0_us, source) = self.event_or_dispatch_us(p.timestamp);
                    out.push(DesktopEvent::Pen(PenSample {
                        id: p.which,
                        phase: PenPhase::Down,
                        x: p.x.round() as i32,
                        y: p.y.round() as i32,
                        pressure: sample_state.pressure,
                        tilt_x: sample_state.tilt_x,
                        tilt_y: sample_state.tilt_y,
                        t0_us,
                        source,
                    }));
                }
            }
            SDL_EVENT_PEN_MOTION => {
                // SAFETY: `etype` verified as `SDL_EVENT_PEN_MOTION`.
                let p = unsafe { ev.pmotion };
                // Hover never starts or continues a stroke (matches Win32 POINTER_FLAG_INCONTACT).
                if p.window_id == self.window_id && (p.pen_state & SDL_PEN_INPUT_DOWN) != 0 {
                    let state = self.pens.entry(p.which).or_default();
                    state.down = true;
                    let sample_state = *state;
                    let (t0_us, source) = self.event_or_dispatch_us(p.timestamp);
                    out.push(DesktopEvent::Pen(PenSample {
                        id: p.which,
                        phase: PenPhase::Move,
                        x: p.x.round() as i32,
                        y: p.y.round() as i32,
                        pressure: sample_state.pressure,
                        tilt_x: sample_state.tilt_x,
                        tilt_y: sample_state.tilt_y,
                        t0_us,
                        source,
                    }));
                }
            }
            SDL_EVENT_PEN_UP => {
                // SAFETY: `etype` verified as `SDL_EVENT_PEN_UP`.
                let p = unsafe { ev.ptouch };
                if p.window_id == self.window_id {
                    let state = self.pens.entry(p.which).or_default();
                    state.down = false;
                    let sample_state = *state;
                    let (t0_us, source) = self.event_or_dispatch_us(p.timestamp);
                    out.push(DesktopEvent::Pen(PenSample {
                        id: p.which,
                        phase: PenPhase::Up,
                        x: p.x.round() as i32,
                        y: p.y.round() as i32,
                        pressure: 0.0,
                        tilt_x: sample_state.tilt_x,
                        tilt_y: sample_state.tilt_y,
                        t0_us,
                        source,
                    }));
                }
            }
            _ => {}
        }
    }

    /// Software blit of a packed BGRA8 framebuffer into the SDL window surface.
    ///
    /// Forbidden once a GPU surface has been created on this window (Risk R9).
    pub fn present_bgra(
        &self,
        bgra_bytes: &[u8],
        width: usize,
        height: usize,
    ) -> Result<(), String> {
        if width != self.width || height != self.height {
            return Err(format!(
                "framebuffer is {}x{} but window is {}x{}",
                width, height, self.width, self.height
            ));
        }
        let expected = width
            .checked_mul(height)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "framebuffer byte size overflow".to_string())?;
        if bgra_bytes.len() != expected {
            return Err(format!(
                "framebuffer buffer length {} != expected {}",
                bgra_bytes.len(),
                expected
            ));
        }
        if self.gpu_surface_created.get() {
            return Err(
                "SDL software present_bgra is disabled after a GPU surface has been created for this window"
                    .to_string(),
            );
        }

        let api = &self.rt.api;
        // SAFETY: `self.window` is a valid live SDL_Window owned by this thread.
        let flags = unsafe { (api.get_window_flags)(self.window.as_ptr()) };
        if (flags & (SDL_WINDOW_HIDDEN | SDL_WINDOW_MINIMIZED)) != 0 {
            return Ok(());
        }

        // SAFETY: `self.window` is valid and no GPU surface has been attached (checked above).
        let surf_ptr = unsafe { (api.get_window_surface)(self.window.as_ptr()) };
        if surf_ptr.is_null() {
            return Err(format!("SDL_GetWindowSurface failed: {}", api.last_error()));
        }

        {
            // SAFETY: `surf_ptr` is a valid non-null `SDL_Surface*` owned by `self.window`.
            let surf = unsafe { &*surf_ptr };
            if surf.w <= 0 || surf.h <= 0 || surf.pitch <= 0 || surf.pixels.is_null() {
                return Err(format!(
                    "SDL window surface has invalid geometry {}x{} pitch={}",
                    surf.w, surf.h, surf.pitch
                ));
            }
            if surf.w as usize != width || surf.h as usize != height {
                return Err(format!(
                    "SDL window surface is {}x{} but framebuffer is {}x{}",
                    surf.w, surf.h, width, height
                ));
            }
            if surf.format == SDL_PIXELFORMAT_UNKNOWN {
                return Err("SDL window surface reported unknown pixel format".to_string());
            }

            let needs_lock = (surf.flags & SDL_SURFACE_LOCK_NEEDED) != 0;
            if needs_lock {
                // SAFETY: `surf_ptr` is valid and requires locking before pixel writes.
                if !unsafe { (api.lock_surface)(surf_ptr) } {
                    return Err(format!("SDL_LockSurface failed: {}", api.last_error()));
                }
            }
            let _lock_guard = SurfaceLockGuard {
                api,
                surface: surf_ptr,
                locked: needs_lock,
            };

            let row_bytes = width * 4;
            let dst_pitch = surf.pitch as usize;
            if dst_pitch < row_bytes {
                return Err(format!(
                    "SDL window surface pitch {} < row bytes {}",
                    dst_pitch, row_bytes
                ));
            }

            match surf.format {
                SDL_PIXELFORMAT_XRGB8888 | SDL_PIXELFORMAT_ARGB8888 => {
                    let force_opaque = surf.format == SDL_PIXELFORMAT_ARGB8888;
                    let dst_base = surf.pixels.cast::<u8>();
                    for row in 0..height {
                        let src_row = &bgra_bytes[row * row_bytes..(row + 1) * row_bytes];
                        // SAFETY: `row < height`, `dst_pitch >= row_bytes`, and `surf.pixels`
                        // points to `height * dst_pitch` writable bytes while locked.
                        let dst_row = unsafe {
                            core::slice::from_raw_parts_mut(
                                dst_base.add(row * dst_pitch),
                                row_bytes,
                            )
                        };
                        dst_row.copy_from_slice(src_row);
                        if force_opaque {
                            for px in dst_row.as_chunks_mut::<4>().0 {
                                px[3] = 0xFF;
                            }
                        }
                    }
                }
                SDL_PIXELFORMAT_ABGR8888
                | SDL_PIXELFORMAT_XBGR8888
                | SDL_PIXELFORMAT_RGBA8888
                | SDL_PIXELFORMAT_RGBX8888
                | SDL_PIXELFORMAT_BGRA8888
                | SDL_PIXELFORMAT_BGRX8888 => {
                    // SAFETY: Source and destination buffers match `width x height` and pitches.
                    let ok = unsafe {
                        (api.convert_pixels)(
                            width as c_int,
                            height as c_int,
                            SDL_PIXELFORMAT_BGRA32,
                            bgra_bytes.as_ptr().cast(),
                            row_bytes as c_int,
                            surf.format,
                            surf.pixels,
                            surf.pitch,
                        )
                    };
                    if !ok {
                        return Err(format!(
                            "SDL_ConvertPixels failed for format 0x{:08x}: {}",
                            surf.format,
                            api.last_error()
                        ));
                    }
                }
                other => {
                    return Err(format!(
                        "unsupported SDL window surface pixel format 0x{other:08x}"
                    ));
                }
            }
        }

        // SAFETY: `self.window` is valid and surface is unlocked before update.
        if !unsafe { (api.update_window_surface)(self.window.as_ptr()) } {
            return Err(format!(
                "SDL_UpdateWindowSurface failed: {}",
                api.last_error()
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn window_id(&self) -> u32 {
        self.window_id
    }
}

impl Drop for LinuxDesktopWindow {
    fn drop(&mut self) {
        let api = &self.rt.api;
        if self.text_input_active.get() {
            // SAFETY: `self.window` is still live on this thread.
            unsafe {
                let _ = (api.stop_text_input)(self.window.as_ptr());
            }
        }
        // SAFETY: `self.window` was created by `SDL_CreateWindow` and is destroyed exactly once.
        unsafe {
            (api.destroy_window)(self.window.as_ptr());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::keymap::{
        SDL_SCANCODE_A, SDL_SCANCODE_F1, SDL_SCANCODE_LEFTBRACKET, VK_OEM_4,
    };
    use crate::linux::sdl3::{
        SDL_KMOD_LCTRL, SDL_KMOD_LSHIFT, SDL_MOUSEWHEEL_NORMAL, SdlKeyboardEvent,
        SdlMouseButtonEvent, SdlMouseMotionEvent, SdlMouseWheelEvent, SdlPenAxisEvent,
        SdlPenMotionEvent, SdlPenProximityEvent, SdlPenTouchEvent, SdlTextInputEvent,
        SdlWindowEvent, test_support::on_dummy_sdl_thread,
    };

    fn push_event(api: &Sdl3Api, mut ev: SdlEvent) {
        // SAFETY: `ev` is an initialized `SdlEvent` pushed on the SDL owning thread.
        let pushed = unsafe { (api.push_event)(&mut ev) };
        assert!(pushed, "SDL_PushEvent failed: {}", api.last_error());
    }

    fn open_dummy_window(
        rt: &'static SdlVideoRuntime,
        placement: DesktopPlacement,
    ) -> LinuxDesktopWindow {
        let mut win =
            LinuxDesktopWindow::open_with_runtime(rt, c"DummyTest", 64, 48, placement).unwrap();
        // Drain any initial window-creation events from SDL's queue.
        let _ = win.pump_events();
        win
    }

    #[test]
    fn offscreen_placement_returns_clean_err() {
        let err = LinuxDesktopWindow::open(
            "Offscreen",
            320,
            240,
            DesktopPlacement::OffScreen,
            DesktopWindowOptions::default(),
        )
        .err()
        .expect("OffScreen must fail on Linux per D3(a)");
        assert!(err.contains("OffScreen"), "{err}");
    }

    #[test]
    fn event_translation_key_text_mouse_wheel_pen_and_controls() {
        on_dummy_sdl_thread(|rt| {
            let api = &rt.api;
            let mut win = open_dummy_window(rt, DesktopPlacement::Normal);
            assert_eq!(win.backend_name(), "dummy");
            assert_eq!(win.hwnd(), 0);
            assert_eq!(win.hinstance(), 0);
            assert_eq!((win.width(), win.height()), (64, 48));

            let wid = win.window_id();
            let other_wid = wid.wrapping_add(999);
            // SAFETY: `SDL_GetTicksNS` has no pointer preconditions.
            let ts = unsafe { (api.get_ticks_ns)() };

            // 1. KeyDown + KeyUp (and ignored event for another window ID)
            let mut ev = SdlEvent::zeroed();
            ev.key = SdlKeyboardEvent {
                r#type: SDL_EVENT_KEY_DOWN,
                reserved: 0,
                timestamp: ts,
                window_id: other_wid,
                which: 1,
                scancode: SDL_SCANCODE_F1 + 3,
                key: 0,
                r#mod: 0,
                raw: 0,
                down: true,
                repeat: false,
            };
            push_event(api, ev);

            let mut ev = SdlEvent::zeroed();
            ev.key = SdlKeyboardEvent {
                r#type: SDL_EVENT_KEY_DOWN,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                which: 1,
                scancode: SDL_SCANCODE_A,
                key: b'a' as u32,
                r#mod: SDL_KMOD_LCTRL | SDL_KMOD_LSHIFT,
                raw: 0,
                down: true,
                repeat: true,
            };
            push_event(api, ev);

            let mut ev = SdlEvent::zeroed();
            ev.key = SdlKeyboardEvent {
                r#type: SDL_EVENT_KEY_UP,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                which: 1,
                scancode: SDL_SCANCODE_LEFTBRACKET,
                key: b'[' as u32,
                r#mod: 0,
                raw: 0,
                down: false,
                repeat: false,
            };
            push_event(api, ev);

            // 2. Text input: ASCII passes, non-ASCII and control chars are dropped (D6)
            let ascii_and_unicode = CString::new("A\u{00E9}\u{1F680}~\x07").unwrap();
            let mut ev = SdlEvent::zeroed();
            ev.text = SdlTextInputEvent {
                r#type: SDL_EVENT_TEXT_INPUT,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                text: ascii_and_unicode.as_ptr(),
            };
            push_event(api, ev);

            let non_ascii_only = CString::new("\u{03B1}\u{4E2D}").unwrap();
            let mut ev = SdlEvent::zeroed();
            ev.text = SdlTextInputEvent {
                r#type: SDL_EVENT_TEXT_INPUT,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                text: non_ascii_only.as_ptr(),
            };
            push_event(api, ev);

            // 3. Mouse button, motion, and wheel (120 per notch, normal and flipped)
            let mut ev = SdlEvent::zeroed();
            ev.button = SdlMouseButtonEvent {
                r#type: SDL_EVENT_MOUSE_BUTTON_DOWN,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                which: 1,
                button: SDL_BUTTON_LEFT,
                down: true,
                clicks: 1,
                padding: 0,
                x: 12.6,
                y: 34.4,
            };
            push_event(api, ev);

            let mut ev = SdlEvent::zeroed();
            ev.motion = SdlMouseMotionEvent {
                r#type: SDL_EVENT_MOUSE_MOTION,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                which: 1,
                state: SDL_BUTTON_LMASK | SDL_BUTTON_MMASK,
                x: 15.2,
                y: 36.8,
                xrel: 2.6,
                yrel: 2.4,
            };
            push_event(api, ev);

            let mut ev = SdlEvent::zeroed();
            ev.wheel = SdlMouseWheelEvent {
                r#type: SDL_EVENT_MOUSE_WHEEL,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                which: 1,
                x: 0.0,
                y: 1.5,
                direction: SDL_MOUSEWHEEL_NORMAL,
                mouse_x: 15.0,
                mouse_y: 37.0,
                integer_x: 0,
                integer_y: 1,
            };
            push_event(api, ev);

            let mut ev = SdlEvent::zeroed();
            ev.wheel = SdlMouseWheelEvent {
                r#type: SDL_EVENT_MOUSE_WHEEL,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                which: 1,
                x: 0.0,
                y: 1.0,
                direction: SDL_MOUSEWHEEL_FLIPPED,
                mouse_x: 15.0,
                mouse_y: 37.0,
                integer_x: 0,
                integer_y: 1,
            };
            push_event(api, ev);

            // 4. Focus lost + close requested
            let mut ev = SdlEvent::zeroed();
            ev.window = SdlWindowEvent {
                r#type: SDL_EVENT_WINDOW_FOCUS_LOST,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                data1: 0,
                data2: 0,
            };
            push_event(api, ev);

            let mut ev = SdlEvent::zeroed();
            ev.window = SdlWindowEvent {
                r#type: SDL_EVENT_WINDOW_CLOSE_REQUESTED,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                data1: 0,
                data2: 0,
            };
            push_event(api, ev);

            let events = win.pump_events();
            assert!(win.close_requested());
            win.cancel_close();
            assert!(!win.close_requested());

            // Verify exact sequence (other_wid keydown was ignored; non-ASCII text produced no Char)
            assert_eq!(events.len(), 10, "unexpected events: {events:?}");
            assert!(matches!(
                events[0],
                DesktopEvent::KeyDown {
                    vk: 0x41,
                    is_repeat: true,
                    ctrl: true,
                    shift: true,
                    ..
                }
            ));
            assert_eq!(events[1], DesktopEvent::KeyUp { vk: VK_OEM_4 });
            assert_eq!(events[2], DesktopEvent::Char('A'));
            assert_eq!(events[3], DesktopEvent::Char('~'));
            assert!(matches!(
                events[4],
                DesktopEvent::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x: 13,
                    y: 34,
                    ..
                }
            ));
            assert!(matches!(
                events[5],
                DesktopEvent::MouseMove {
                    x: 15,
                    y: 37,
                    lbutton: true,
                    rbutton: false,
                    mbutton: true,
                    ..
                }
            ));
            assert_eq!(events[6], DesktopEvent::MouseWheel { delta: 180 });
            assert_eq!(events[7], DesktopEvent::MouseWheel { delta: -120 });
            assert_eq!(events[8], DesktopEvent::KillFocus);
            assert_eq!(events[9], DesktopEvent::Close);
        });
    }

    #[test]
    fn pen_translation_clamps_tilt_and_ignores_hover_and_promoted_mouse() {
        on_dummy_sdl_thread(|rt| {
            let api = &rt.api;
            let mut win = open_dummy_window(rt, DesktopPlacement::Normal);
            win.enable_direct_pen();
            let wid = win.window_id();
            // SAFETY: `SDL_GetTicksNS` has no pointer preconditions.
            let ts = unsafe { (api.get_ticks_ns)() };

            // Promoted mouse event from SDL_PEN_MOUSEID must be suppressed after enable_direct_pen.
            let mut ev = SdlEvent::zeroed();
            ev.motion = SdlMouseMotionEvent {
                r#type: SDL_EVENT_MOUSE_MOTION,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                which: SDL_PEN_MOUSEID,
                state: SDL_BUTTON_LMASK,
                x: 10.0,
                y: 10.0,
                xrel: 1.0,
                yrel: 1.0,
            };
            push_event(api, ev);

            // Hover motion (pen_state without SDL_PEN_INPUT_DOWN) must not emit PenSample.
            let mut ev = SdlEvent::zeroed();
            ev.pmotion = SdlPenMotionEvent {
                r#type: SDL_EVENT_PEN_MOTION,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                which: 7,
                pen_state: 0,
                x: 20.0,
                y: 30.0,
            };
            push_event(api, ev);

            // Proximity in + out-of-range tilt axes + pressure axis before PenDown.
            let mut ev = SdlEvent::zeroed();
            ev.pproximity = SdlPenProximityEvent {
                r#type: SDL_EVENT_PEN_PROXIMITY_IN,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                which: 7,
            };
            push_event(api, ev);

            for &(axis, value) in &[
                (SDL_PEN_AXIS_PRESSURE, 1.5_f32),
                (SDL_PEN_AXIS_XTILT, -135.0_f32),
                (SDL_PEN_AXIS_YTILT, 120.0_f32),
            ] {
                let mut ev = SdlEvent::zeroed();
                ev.paxis = SdlPenAxisEvent {
                    r#type: SDL_EVENT_PEN_AXIS,
                    reserved: 0,
                    timestamp: ts,
                    window_id: wid,
                    which: 7,
                    pen_state: 0,
                    x: 40.0,
                    y: 50.0,
                    axis,
                    value,
                };
                push_event(api, ev);
            }

            let mut ev = SdlEvent::zeroed();
            ev.ptouch = SdlPenTouchEvent {
                r#type: SDL_EVENT_PEN_DOWN,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                which: 7,
                pen_state: SDL_PEN_INPUT_DOWN,
                x: 40.2,
                y: 50.7,
                eraser: false,
                down: true,
            };
            push_event(api, ev);

            // Proximity out while down emits Cancel.
            let mut ev = SdlEvent::zeroed();
            ev.pproximity = SdlPenProximityEvent {
                r#type: SDL_EVENT_PEN_PROXIMITY_OUT,
                reserved: 0,
                timestamp: ts,
                window_id: wid,
                which: 7,
            };
            push_event(api, ev);

            let events = win.pump_events();
            assert_eq!(events.len(), 2, "unexpected pen events: {events:?}");

            match events[0] {
                DesktopEvent::Pen(sample) => {
                    assert!(sample.valid());
                    assert_eq!(sample.id, 7);
                    assert_eq!(sample.phase, PenPhase::Down);
                    assert_eq!((sample.x, sample.y), (40, 51));
                    assert_eq!(sample.pressure, 1.0);
                    assert_eq!(sample.tilt_x, -90);
                    assert_eq!(sample.tilt_y, 90);
                    assert_eq!(sample.source, PenTimeSource::PointerQpc);
                }
                other => panic!("expected Pen(Down), got {other:?}"),
            }

            match events[1] {
                DesktopEvent::Pen(sample) => {
                    assert!(sample.valid());
                    assert_eq!(sample.id, 7);
                    assert_eq!(sample.phase, PenPhase::Cancel);
                    assert_eq!(sample.pressure, 0.0);
                }
                other => panic!("expected Pen(Cancel), got {other:?}"),
            }
        });
    }

    #[test]
    fn software_present_and_r9_gpu_surface_guard() {
        on_dummy_sdl_thread(|rt| {
            let win = open_dummy_window(rt, DesktopPlacement::Normal);
            let mut bgra = vec![0u8; 64 * 48 * 4];
            for (i, px) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                px[0] = (i % 256) as u8;
                px[1] = ((i / 64) % 256) as u8;
                px[2] = 0x80;
                px[3] = 0xFF;
            }
            win.present_bgra(&bgra, 64, 48).unwrap();

            // Negative controls: dimension mismatch and length mismatch return Err.
            assert!(win.present_bgra(&bgra, 32, 48).is_err());
            assert!(win.present_bgra(&bgra[..16], 64, 48).is_err());

            // Negative control (Risk R9): after GPU surface is marked created, software present fails.
            win.mark_gpu_surface_created();
            let err = win
                .present_bgra(&bgra, 64, 48)
                .expect_err("present_bgra must fail after mark_gpu_surface_created");
            assert!(err.contains("GPU surface"), "{err}");

            // Minimised (hidden) window skips present cleanly.
            let hidden = open_dummy_window(rt, DesktopPlacement::Minimised);
            hidden.present_bgra(&bgra, 64, 48).unwrap();
        });
    }
}

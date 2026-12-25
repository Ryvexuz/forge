//! `UiWindow` on SDL3.

use super::keymap::ui_key_to_vk;
use super::sdl3::{
    SDL_BUTTON_LEFT, SDL_BUTTON_MIDDLE, SDL_BUTTON_RIGHT, SDL_EVENT_KEY_DOWN, SDL_EVENT_KEY_UP,
    SDL_EVENT_MOUSE_BUTTON_DOWN, SDL_EVENT_MOUSE_BUTTON_UP, SDL_EVENT_MOUSE_MOTION,
    SDL_EVENT_MOUSE_WHEEL, SDL_EVENT_PEN_AXIS, SDL_EVENT_PEN_DOWN, SDL_EVENT_PEN_MOTION,
    SDL_EVENT_PEN_PROXIMITY_OUT, SDL_EVENT_PEN_UP, SDL_EVENT_QUIT, SDL_EVENT_TEXT_EDITING,
    SDL_EVENT_TEXT_INPUT, SDL_EVENT_USER, SDL_EVENT_WINDOW_CLOSE_REQUESTED,
    SDL_EVENT_WINDOW_FOCUS_GAINED, SDL_EVENT_WINDOW_FOCUS_LOST, SDL_KMOD_ALT, SDL_KMOD_CTRL,
    SDL_KMOD_SHIFT, SDL_PEN_AXIS_PRESSURE, SDL_PEN_AXIS_ROTATION, SDL_PEN_AXIS_XTILT,
    SDL_PEN_AXIS_YTILT, SDL_PEN_INPUT_DOWN, SDL_WINDOW_HIDDEN, SDL_WINDOW_INPUT_FOCUS,
    SDL_WINDOW_MINIMIZED, Sdl3Api, SdlEvent, SdlVideoRuntime, SdlWindow, acquire_video_runtime,
};
use super::window::{blit_window_surface, native_window_handle, pump_sdl};
use crate::desktop::NativeWindowHandle;
use crate::events::{EventKind, InputEvent, KeyModifiers, MouseButton, WindowId};
use crate::latency::{Clock, QpcClock};
use crate::pen::normalize_pen_rotation_degrees;
use crate::ui_window::{CaretArea, ClipboardImage, Cursor, UiWindowOptions};
use core::ffi::{CStr, c_char, c_int, c_void};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CString;
use std::marker::PhantomData;
use std::ptr::{NonNull, null, null_mut};
use std::sync::OnceLock;
use std::time::Duration;

const SDL_WINDOW_FULLSCREEN: u64 = 0x1;
const SDL_WINDOW_OCCLUDED: u64 = 0x4;
const SDL_WINDOW_RESIZABLE: u64 = 0x20;
const SDL_WINDOW_ALWAYS_ON_TOP: u64 = 0x1_0000;
const SDL_WINDOW_HIGH_PIXEL_DENSITY: u64 = 0x2000;

const SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED: u32 = 0x207;
const SDL_EVENT_WINDOW_MOUSE_LEAVE: u32 = 0x20D;
const SDL_EVENT_WINDOW_DISPLAY_SCALE_CHANGED: u32 = 0x214;
const SDL_EVENT_PINCH_BEGIN: u32 = 0x710;
const SDL_EVENT_PINCH_UPDATE: u32 = 0x711;
const SDL_EVENT_PINCH_END: u32 = 0x712;
const SDL_EVENT_DROP_FILE: u32 = 0x1000;
const SDL_EVENT_DROP_TEXT: u32 = 0x1001;
const SDL_EVENT_DROP_BEGIN: u32 = 0x1002;
const SDL_EVENT_DROP_COMPLETE: u32 = 0x1003;
const SDL_EVENT_DROP_POSITION: u32 = 0x1004;

const SDL_KMOD_GUI: u16 = 0x0C00;
const PNG: &CStr = c"image/png";

#[repr(C)]
#[derive(Clone, Copy)]
struct SdlTextEditingEvent {
    r#type: u32,
    reserved: u32,
    timestamp: u64,
    window_id: u32,
    text: *const c_char,
    start: i32,
    length: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SdlDropEvent {
    r#type: u32,
    reserved: u32,
    timestamp: u64,
    window_id: u32,
    x: f32,
    y: f32,
    source: *const c_char,
    data: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SdlPinchEvent {
    r#type: u32,
    reserved: u32,
    timestamp: u64,
    scale: f32,
    window_id: u32,
}

#[repr(C)]
#[derive(Default)]
struct SdlRect {
    x: c_int,
    y: c_int,
    w: c_int,
    h: c_int,
}

#[repr(C)]
struct SdlCursor {
    _private: [u8; 0],
}

// Offsets from SDL_events.h, release 3.4.22.
const _: () = {
    use core::mem::offset_of;
    assert!(offset_of!(SdlTextEditingEvent, window_id) == 16);
    assert!(offset_of!(SdlDropEvent, window_id) == 16);
    assert!(offset_of!(SdlDropEvent, x) == 20);
    assert!(offset_of!(SdlDropEvent, y) == 24);
    assert!(offset_of!(SdlPinchEvent, scale) == 16);
    assert!(offset_of!(SdlPinchEvent, window_id) == 20);
    #[cfg(target_pointer_width = "64")]
    {
        assert!(offset_of!(SdlTextEditingEvent, text) == 24);
        assert!(offset_of!(SdlTextEditingEvent, start) == 32);
        assert!(offset_of!(SdlTextEditingEvent, length) == 36);
        assert!(offset_of!(SdlDropEvent, source) == 32);
        assert!(offset_of!(SdlDropEvent, data) == 40);
    }
};

type ClipboardData = unsafe extern "C" fn(*mut c_void, *const c_char, *mut usize) -> *const c_void;
type ClipboardCleanup = unsafe extern "C" fn(*mut c_void);

/// The SDL functions only interface windows use. All of them exist since 3.2.0.
struct UiApi {
    get_key_from_scancode: unsafe extern "C" fn(u32, u16, bool) -> u32,
    wait_event_timeout: unsafe extern "C" fn(*mut SdlEvent, i32) -> bool,
    set_window_title: unsafe extern "C" fn(*mut SdlWindow, *const c_char) -> bool,
    get_window_size: unsafe extern "C" fn(*mut SdlWindow, *mut c_int, *mut c_int) -> bool,
    set_window_size: unsafe extern "C" fn(*mut SdlWindow, c_int, c_int) -> bool,
    get_window_position: unsafe extern "C" fn(*mut SdlWindow, *mut c_int, *mut c_int) -> bool,
    set_window_position: unsafe extern "C" fn(*mut SdlWindow, c_int, c_int) -> bool,
    raise_window: unsafe extern "C" fn(*mut SdlWindow) -> bool,
    set_window_parent: unsafe extern "C" fn(*mut SdlWindow, *mut SdlWindow) -> bool,
    set_window_fullscreen: unsafe extern "C" fn(*mut SdlWindow, bool) -> bool,
    set_window_always_on_top: unsafe extern "C" fn(*mut SdlWindow, bool) -> bool,
    get_display_for_rect: unsafe extern "C" fn(*const SdlRect) -> u32,
    get_display_usable_bounds: unsafe extern "C" fn(u32, *mut SdlRect) -> bool,
    get_primary_text: unsafe extern "C" fn() -> *mut c_char,
    set_primary_text: unsafe extern "C" fn(*const c_char) -> bool,
    get_window_pixel_density: unsafe extern "C" fn(*mut SdlWindow) -> f32,
    set_text_input_area: unsafe extern "C" fn(*mut SdlWindow, *const SdlRect, c_int) -> bool,
    clear_composition: unsafe extern "C" fn(*mut SdlWindow) -> bool,
    create_system_cursor: unsafe extern "C" fn(c_int) -> *mut SdlCursor,
    set_cursor: unsafe extern "C" fn(*mut SdlCursor) -> bool,
    show_cursor: unsafe extern "C" fn() -> bool,
    hide_cursor: unsafe extern "C" fn() -> bool,
    get_clipboard_text: unsafe extern "C" fn() -> *mut c_char,
    set_clipboard_text: unsafe extern "C" fn(*const c_char) -> bool,
    get_clipboard_data: unsafe extern "C" fn(*const c_char, *mut usize) -> *mut c_void,
    set_clipboard_data: unsafe extern "C" fn(
        ClipboardData,
        ClipboardCleanup,
        *mut c_void,
        *const *const c_char,
        usize,
    ) -> bool,
}

fn ui_api(api: &Sdl3Api) -> Result<&'static UiApi, String> {
    static API: OnceLock<Result<UiApi, String>> = OnceLock::new();
    API.get_or_init(|| {
        macro_rules! resolve {
            ($name:literal) => {
                // SAFETY: Each field's signature matches SDL3's stable C ABI, and
                // the library stays loaded for the life of the process.
                unsafe { api.library().symbol($name) }
                    .map_err(|e| format!("failed to resolve SDL3 symbol: {e}"))?
            };
        }
        Ok(UiApi {
            get_key_from_scancode: resolve!(c"SDL_GetKeyFromScancode"),
            wait_event_timeout: resolve!(c"SDL_WaitEventTimeout"),
            set_window_title: resolve!(c"SDL_SetWindowTitle"),
            get_window_size: resolve!(c"SDL_GetWindowSize"),
            set_window_size: resolve!(c"SDL_SetWindowSize"),
            get_window_position: resolve!(c"SDL_GetWindowPosition"),
            set_window_position: resolve!(c"SDL_SetWindowPosition"),
            raise_window: resolve!(c"SDL_RaiseWindow"),
            set_window_parent: resolve!(c"SDL_SetWindowParent"),
            set_window_fullscreen: resolve!(c"SDL_SetWindowFullscreen"),
            set_window_always_on_top: resolve!(c"SDL_SetWindowAlwaysOnTop"),
            get_display_for_rect: resolve!(c"SDL_GetDisplayForRect"),
            get_display_usable_bounds: resolve!(c"SDL_GetDisplayUsableBounds"),
            get_primary_text: resolve!(c"SDL_GetPrimarySelectionText"),
            set_primary_text: resolve!(c"SDL_SetPrimarySelectionText"),
            get_window_pixel_density: resolve!(c"SDL_GetWindowPixelDensity"),
            set_text_input_area: resolve!(c"SDL_SetTextInputArea"),
            clear_composition: resolve!(c"SDL_ClearComposition"),
            create_system_cursor: resolve!(c"SDL_CreateSystemCursor"),
            set_cursor: resolve!(c"SDL_SetCursor"),
            show_cursor: resolve!(c"SDL_ShowCursor"),
            hide_cursor: resolve!(c"SDL_HideCursor"),
            get_clipboard_text: resolve!(c"SDL_GetClipboardText"),
            set_clipboard_text: resolve!(c"SDL_SetClipboardText"),
            get_clipboard_data: resolve!(c"SDL_GetClipboardData"),
            set_clipboard_data: resolve!(c"SDL_SetClipboardData"),
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

#[derive(Clone, Copy, Default)]
struct Pen {
    down: bool,
    pressure: f32,
    tilt_x: i16,
    tilt_y: i16,
    rotation: u16,
}

/// What the queue has to know about a window to turn SDL's events into ours.
struct Queue {
    window: *mut SdlWindow,
    events: Vec<(u64, EventKind)>,
    /// Physical pixels to one SDL window coordinate.
    density: f32,
    modifiers: KeyModifiers,
    pen: Pen,
    /// Whether SDL is delivering text itself, through the input method.
    composing: bool,
    mouse_held: bool,
}

// SDL has one process-wide queue, owned by the thread that owns video.
thread_local! {
    static QUEUES: RefCell<HashMap<u32, Queue>> = RefCell::default();
    /// SDL has one pointer shape for all windows.
    static CURSORS: RefCell<Cursors> = RefCell::default();
}

#[derive(Default)]
struct Cursors {
    shown: Option<Cursor>,
    made: HashMap<Cursor, *mut SdlCursor>,
}

/// Takes an event that belongs to an interface window. Returns false for
/// everything else, which goes to `DesktopWindow`. Pointers in the event are
/// only valid until the next poll, so all data is copied here.
pub(super) fn take_event(api: &Sdl3Api, event: &SdlEvent) -> bool {
    QUEUES.with_borrow_mut(|queues| {
        if queues.is_empty() {
            return false;
        }
        // SAFETY: every event starts with its type and timestamp.
        let common = unsafe { event.common };
        if common.r#type == SDL_EVENT_QUIT {
            for queue in queues.values_mut() {
                queue.events.push((common.timestamp, EventKind::Close));
            }
            return false;
        }
        let is_pinch = (SDL_EVENT_PINCH_BEGIN..=SDL_EVENT_PINCH_END).contains(&common.r#type);
        let id = if is_pinch {
            // SAFETY: the type says this is a pinch event.
            unsafe { read_as::<SdlPinchEvent>(event) }.window_id
        } else {
            match common.r#type {
                // Window, key, text, mouse, drop and pen events keep the window
                // id in the same place.
                0x200..=0x2FF
                | 0x300..=0x303
                | 0x400..=0x403
                | 0x1000..=0x1004
                | 0x1300..=0x1307 => {
                    // SAFETY: these events all have the window id at offset 16.
                    unsafe { event.window.window_id }
                }
                _ => return false,
            }
        };
        let Some(queue) = queues.get_mut(&id) else {
            return false;
        };
        // SAFETY: the event came from SDL, so its fields match its type.
        unsafe { queue.translate(api, event) };
        true
    })
}

/// # Safety
/// `T` must be the SDL struct for the event's type.
unsafe fn read_as<T: Copy>(event: &SdlEvent) -> T {
    const { assert!(size_of::<T>() <= size_of::<SdlEvent>() && align_of::<T>() <= 8) };
    // SAFETY: the union is 128 bytes, aligned to 8, and starts every event.
    unsafe { *(event as *const SdlEvent).cast::<T>() }
}

/// # Safety
/// `text` is null or a NUL-terminated string that stays valid for the call.
unsafe fn owned(text: *const c_char) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: checked for null; the caller promises the rest.
    Some(
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned(),
    )
}

fn modifiers_from(state: u16) -> KeyModifiers {
    KeyModifiers {
        shift: state & SDL_KMOD_SHIFT != 0,
        ctrl: state & SDL_KMOD_CTRL != 0,
        alt: state & SDL_KMOD_ALT != 0,
        system: state & SDL_KMOD_GUI != 0,
    }
}

impl Queue {
    fn pixels(&self, x: f32, y: f32) -> (i32, i32) {
        (
            (x * self.density).round() as i32,
            (y * self.density).round() as i32,
        )
    }

    fn set_modifiers(&mut self, time: u64, modifiers: KeyModifiers) {
        if self.modifiers != modifiers {
            self.modifiers = modifiers;
            self.events.push((time, EventKind::Modifiers(modifiers)));
        }
    }

    fn pen_sample(&mut self, time: u64, x: f32, y: f32, down: bool) {
        let (x, y) = self.pixels(x, y);
        let pen = self.pen;
        self.events.push((
            time,
            EventKind::Pen {
                x,
                y,
                pressure: if down { pen.pressure } else { 0.0 },
                tilt_x: pen.tilt_x,
                tilt_y: pen.tilt_y,
                rotation: pen.rotation,
            },
        ));
    }

    /// # Safety
    /// The event must come from SDL, so that its fields match its type.
    unsafe fn translate(&mut self, api: &Sdl3Api, event: &SdlEvent) {
        // SAFETY: every union field below is the one SDL uses for the matched type.
        unsafe {
            let time = event.common.timestamp;
            let mut push = |kind| self.events.push((time, kind));
            match event.r#type {
                SDL_EVENT_WINDOW_CLOSE_REQUESTED => push(EventKind::Close),
                SDL_EVENT_WINDOW_FOCUS_GAINED => {
                    push(EventKind::Focus { gained: true });
                    // Keys pressed while another window had the keyboard.
                    self.set_modifiers(time, modifiers_from((api.get_mod_state)()));
                }
                SDL_EVENT_WINDOW_FOCUS_LOST => {
                    push(EventKind::Focus { gained: false });
                    self.set_modifiers(time, KeyModifiers::default());
                }
                SDL_EVENT_WINDOW_MOUSE_LEAVE => push(EventKind::PointerLeft),
                SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED | SDL_EVENT_WINDOW_DISPLAY_SCALE_CHANGED => {
                    self.refresh_geometry(api, time);
                }
                SDL_EVENT_KEY_DOWN | SDL_EVENT_KEY_UP => {
                    let key = event.key;
                    self.set_modifiers(time, modifiers_from(key.r#mod));
                    if let Some(code) = ui_key_to_vk(key.scancode, key.key) {
                        self.events.push((
                            time,
                            EventKind::Key {
                                code,
                                down: key.down,
                            },
                        ));
                    }
                    if key.down && !self.composing {
                        self.type_key(api, time, key.scancode, key.r#mod);
                    }
                }
                SDL_EVENT_TEXT_INPUT => {
                    if let Some(text) = owned(event.text.text) {
                        push(EventKind::Text(text));
                    }
                }
                SDL_EVENT_TEXT_EDITING => {
                    let edit: SdlTextEditingEvent = read_as(event);
                    let selection = u32::try_from(edit.start)
                        .ok()
                        .zip(u32::try_from(edit.length).ok());
                    push(EventKind::Composition {
                        text: owned(edit.text).unwrap_or_default(),
                        selection,
                    });
                }
                SDL_EVENT_MOUSE_MOTION if self.mouse_held => push(EventKind::MouseMotion {
                    dx: event.motion.xrel,
                    dy: event.motion.yrel,
                }),
                SDL_EVENT_MOUSE_MOTION => {
                    let (x, y) = self.pixels(event.motion.x, event.motion.y);
                    self.events.push((time, EventKind::MouseMove { x, y }));
                }
                SDL_EVENT_MOUSE_BUTTON_DOWN | SDL_EVENT_MOUSE_BUTTON_UP => {
                    let (x, y) = self.pixels(event.button.x, event.button.y);
                    let down = event.button.down;
                    let button = match event.button.button {
                        SDL_BUTTON_LEFT => MouseButton::Left,
                        SDL_BUTTON_MIDDLE => MouseButton::Middle,
                        SDL_BUTTON_RIGHT => MouseButton::Right,
                        button => {
                            self.events
                                .push((time, EventKind::ExtraButton { button, down, x, y }));
                            return;
                        }
                    };
                    self.events
                        .push((time, EventKind::MouseButton { button, down, x, y }));
                }
                // The person's own choice of scroll direction is already in
                // these numbers. An interface follows it.
                SDL_EVENT_MOUSE_WHEEL => push(EventKind::Wheel {
                    x: event.wheel.x,
                    y: event.wheel.y,
                }),
                SDL_EVENT_PINCH_UPDATE => {
                    let scale = read_as::<SdlPinchEvent>(event).scale;
                    if scale.is_finite() && scale > 0.0 {
                        push(EventKind::Pinch { scale });
                    }
                }
                SDL_EVENT_DROP_BEGIN | SDL_EVENT_DROP_POSITION => {
                    let drop: SdlDropEvent = read_as(event);
                    let (x, y) = self.pixels(drop.x, drop.y);
                    self.events.push((time, EventKind::FileHover { x, y }));
                }
                SDL_EVENT_DROP_FILE => {
                    let drop: SdlDropEvent = read_as(event);
                    let (x, y) = self.pixels(drop.x, drop.y);
                    if let Some(path) = owned(drop.data) {
                        self.events.push((time, EventKind::FileDrop { path, x, y }));
                    }
                }
                SDL_EVENT_DROP_TEXT => {
                    if let Some(text) = owned(read_as::<SdlDropEvent>(event).data) {
                        push(EventKind::Text(text));
                    }
                }
                SDL_EVENT_DROP_COMPLETE => push(EventKind::FileLeave),
                SDL_EVENT_PEN_AXIS => {
                    let axis = event.paxis;
                    if axis.value.is_finite() {
                        let degrees = axis.value.round().clamp(-90.0, 90.0) as i16;
                        match axis.axis {
                            SDL_PEN_AXIS_PRESSURE => self.pen.pressure = axis.value.clamp(0.0, 1.0),
                            SDL_PEN_AXIS_XTILT => self.pen.tilt_x = degrees,
                            SDL_PEN_AXIS_YTILT => self.pen.tilt_y = degrees,
                            SDL_PEN_AXIS_ROTATION => {
                                self.pen.rotation =
                                    normalize_pen_rotation_degrees(axis.value).unwrap_or(0);
                            }
                            _ => {}
                        }
                    }
                    if self.pen.down && axis.pen_state & SDL_PEN_INPUT_DOWN != 0 {
                        self.pen_sample(time, axis.x, axis.y, true);
                    }
                }
                SDL_EVENT_PEN_MOTION if self.pen.down => {
                    self.pen_sample(time, event.pmotion.x, event.pmotion.y, true);
                }
                SDL_EVENT_PEN_DOWN | SDL_EVENT_PEN_UP => {
                    let touch = event.ptouch;
                    if self.pen.down != touch.down {
                        self.pen.down = touch.down;
                        self.pen_sample(time, touch.x, touch.y, touch.down);
                    }
                }
                SDL_EVENT_PEN_PROXIMITY_OUT => self.pen = Pen::default(),
                _ => {}
            }
        }
    }

    /// Text for a key while no text field has the keyboard. The input method
    /// is off then, so it cannot start composing in the middle of a list.
    fn type_key(&mut self, api: &Sdl3Api, time: u64, scancode: u32, state: u16) {
        let held = modifiers_from(state);
        if held.ctrl || held.alt || held.system {
            return;
        }
        let Ok(ui) = ui_api(api) else {
            return;
        };
        // SAFETY: a lookup in SDL's keymap on its owning thread.
        let key = unsafe { (ui.get_key_from_scancode)(scancode, state, false) };
        // SDL marks keys without a character with bits 29 and 30.
        if key & 0x6000_0000 == 0
            && let Some(c) = char::from_u32(key)
            && !c.is_control()
        {
            self.events.push((time, EventKind::Text(c.to_string())));
        }
    }

    fn refresh_geometry(&mut self, api: &Sdl3Api, time: u64) {
        let (density, scale, (width, height)) = geometry(api, self.window);
        self.density = density;
        // The scale comes first, so the new size is read with it.
        self.events.push((time, EventKind::Scale { factor: scale }));
        self.events
            .push((time, EventKind::Resize { width, height }));
    }
}

/// Pixels per window coordinate, the interface scale, and the size in pixels.
fn geometry(api: &Sdl3Api, window: *mut SdlWindow) -> (f32, f32, (u32, u32)) {
    let sane = |value: f32| {
        if value.is_finite() && value > 0.0 {
            value
        } else {
            1.0
        }
    };
    let (mut w, mut h) = (0, 0);
    // SAFETY: the window is live on SDL's owning thread, and the outputs are writable.
    let (density, scale) = unsafe {
        (api.get_window_size_in_pixels)(window, &mut w, &mut h);
        (
            ui_api(api).map_or(1.0, |ui| (ui.get_window_pixel_density)(window)),
            (api.get_window_display_scale)(window),
        )
    };
    (
        sane(density),
        sane(scale),
        (w.max(0) as u32, h.max(0) as u32),
    )
}

/// Ends another window's [`UiWindow::wait`] from any thread.
#[derive(Clone)]
pub struct Waker {
    push_event: unsafe extern "C" fn(*mut SdlEvent) -> bool,
}

impl Waker {
    pub fn wake(&self) {
        let mut event = SdlEvent::zeroed();
        event.r#type = SDL_EVENT_USER;
        // SAFETY: SDL allows SDL_PushEvent from any thread and copies the event.
        unsafe {
            (self.push_event)(&mut event);
        }
    }
}

pub struct UiWindow {
    api: &'static Sdl3Api,
    ui: &'static UiApi,
    window: NonNull<SdlWindow>,
    id: u32,
    clock: QpcClock,
    origin_ns: u64,
    caret: Option<CaretArea>,
    _not_send: PhantomData<*const ()>,
}

impl UiWindow {
    pub fn open(title: &str, options: UiWindowOptions) -> Result<Self, String> {
        Self::open_with_runtime(acquire_video_runtime()?, title, options)
    }

    pub(crate) fn open_with_runtime(
        runtime: &'static SdlVideoRuntime,
        title: &str,
        options: UiWindowOptions,
    ) -> Result<Self, String> {
        let api = runtime.api()?;
        let ui = ui_api(api)?;
        let title = CString::new(title).map_err(|_| "window title contains a NUL".to_string())?;
        let (width, height) = options.size;
        let limit = 1..=16_384;
        if !limit.contains(&width) || !limit.contains(&height) {
            return Err(format!("window size {width}x{height} is invalid"));
        }
        let flags = SDL_WINDOW_HIDDEN | SDL_WINDOW_RESIZABLE | SDL_WINDOW_HIGH_PIXEL_DENSITY;
        // SAFETY: the title is NUL-terminated and this is SDL's owning thread.
        let window = NonNull::new(unsafe {
            (api.create_window)(title.as_ptr(), width as c_int, height as c_int, flags)
        })
        .ok_or_else(|| format!("SDL_CreateWindow failed: {}", api.last_error()))?;
        // SAFETY: the window was just created.
        let id = unsafe { (api.get_window_id)(window.as_ptr()) };
        let (density, scale, _) = geometry(api, window.as_ptr());
        // On X11 window coordinates are pixels, so a size in points has to grow
        // with the screen scale. On Wayland the two factors cancel out.
        let grow = |points: u32| (points as f32 * scale / density).round() as c_int;
        // SAFETY: the window is live on its owning thread.
        unsafe {
            (api.set_window_minimum_size)(
                window.as_ptr(),
                grow(options.min_size.0),
                grow(options.min_size.1),
            );
            if grow(width) != width as c_int {
                (ui.set_window_size)(window.as_ptr(), grow(width), grow(height));
            }
        }
        QUEUES.with_borrow_mut(|queues| {
            queues.insert(
                id,
                Queue {
                    window: window.as_ptr(),
                    events: Vec::new(),
                    density,
                    modifiers: KeyModifiers::default(),
                    pen: Pen::default(),
                    composing: false,
                    mouse_held: false,
                },
            )
        });
        let clock = QpcClock::new();
        let this = Self {
            api,
            ui,
            window,
            id,
            clock,
            // SAFETY: SDL_GetTicksNS has no preconditions.
            origin_ns: unsafe { (api.get_ticks_ns)() },
            caret: None,
            _not_send: PhantomData,
        };
        if let Some((x, y)) = options.position {
            this.set_position(x, y);
        }
        if options.visible {
            this.show();
        }
        Ok(this)
    }

    pub fn id(&self) -> WindowId {
        WindowId(u64::from(self.id))
    }

    pub fn native_handle(&self) -> NativeWindowHandle {
        native_window_handle(self.api, self.window.as_ptr())
    }

    pub fn waker(&self) -> Waker {
        Waker {
            push_event: self.api.push_event,
        }
    }

    /// Microseconds since the window opened, on the clock events use.
    pub fn now_us(&self) -> u64 {
        self.clock.now_us()
    }

    /// Everything that happened to this window since the last call.
    pub fn pump(&mut self) -> Vec<InputEvent> {
        pump_sdl(self.api);
        let events = QUEUES.with_borrow_mut(|queues| {
            let queue = queues.get_mut(&self.id).expect("registered window");
            std::mem::take(&mut queue.events)
        });
        let now = self.clock.now_us();
        events
            .into_iter()
            .map(|(time_ns, kind)| InputEvent {
                window: self.id(),
                t0_us: match time_ns.checked_sub(self.origin_ns) {
                    Some(ns) => (ns / 1000).min(now),
                    None => now,
                },
                t1_us: now,
                kind,
            })
            .collect()
    }

    /// Sleeps until something happens to any window, a [`Waker`] is used or
    /// the time is up.
    pub fn wait(&self, timeout: Duration) {
        let waiting = QUEUES.with_borrow(|queues| queues.values().any(|q| !q.events.is_empty()));
        if waiting {
            return;
        }
        let ms = timeout.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
        // SAFETY: a null event leaves the event in the queue for `pump`.
        unsafe {
            (self.ui.wait_event_timeout)(null_mut(), ms);
        }
    }

    /// Size in physical pixels.
    pub fn size(&self) -> (u32, u32) {
        geometry(self.api, self.window.as_ptr()).2
    }

    /// 1.5 on a screen set to 150%.
    pub fn scale(&self) -> f32 {
        geometry(self.api, self.window.as_ptr()).1
    }

    /// The content's corner in screen coordinates. Unknown on Wayland.
    pub fn position(&self) -> Option<(i32, i32)> {
        if self.api.current_video_driver().as_deref() == Some("wayland") {
            return None;
        }
        let (mut x, mut y) = (0, 0);
        // SAFETY: a live window and writable outputs.
        unsafe { (self.ui.get_window_position)(self.window.as_ptr(), &mut x, &mut y) }
            .then_some((x, y))
    }

    /// Moves the content's corner there, or as near as keeps the title bar
    /// within reach: a saved place can be on a screen that is gone.
    pub fn set_position(&self, x: i32, y: i32) {
        let mut size = (0, 0);
        let mut screen = SdlRect::default();
        // SAFETY: a live window on its owning thread and writable outputs.
        let known = unsafe {
            (self.ui.get_window_size)(self.window.as_ptr(), &mut size.0, &mut size.1);
            let area = SdlRect {
                x,
                y,
                w: size.0.max(1),
                h: size.1.max(1),
            };
            let display = (self.ui.get_display_for_rect)(&area);
            display != 0 && (self.ui.get_display_usable_bounds)(display, &mut screen)
        };
        let (x, y) = if known {
            let screen = (screen.x, screen.y, screen.w, screen.h);
            crate::ui_window::within_reach((x, y), size, screen)
        } else {
            (x, y)
        };
        // SAFETY: a live window on its owning thread.
        unsafe {
            (self.ui.set_window_position)(self.window.as_ptr(), x, y);
        }
    }

    pub fn set_size(&self, points: (u32, u32)) {
        let (density, scale, _) = geometry(self.api, self.window.as_ptr());
        let grow = |points: u32| (points.max(1) as f32 * scale / density).round() as c_int;
        // SAFETY: a live window on its owning thread.
        unsafe {
            (self.ui.set_window_size)(self.window.as_ptr(), grow(points.0), grow(points.1));
        }
    }

    fn flags(&self) -> u64 {
        // SAFETY: a live window on its owning thread.
        unsafe { (self.api.get_window_flags)(self.window.as_ptr()) }
    }

    pub fn has_focus(&self) -> bool {
        self.flags() & SDL_WINDOW_INPUT_FOCUS != 0
    }

    pub fn is_minimised(&self) -> bool {
        self.flags() & SDL_WINDOW_MINIMIZED != 0
    }

    /// Whether nobody can see it, for example on another workspace. Not every
    /// desktop tells.
    pub fn is_covered(&self) -> bool {
        self.flags() & SDL_WINDOW_OCCLUDED != 0
    }

    /// Keeps this window above `owner` and minimises it together with it. Drop
    /// it before the owner.
    pub fn set_owner(&self, owner: &UiWindow) {
        // SAFETY: two live windows on their owning thread. Where the desktop
        // has no such order the call fails and nothing changes.
        unsafe {
            (self.ui.set_window_parent)(self.window.as_ptr(), owner.window.as_ptr());
        }
    }

    /// Covers the whole screen the window is on, or goes back to the size
    /// before. The desktop does it a moment later.
    pub fn set_full_screen(&self, on: bool) {
        // SAFETY: a live window on its owning thread.
        unsafe {
            (self.ui.set_window_fullscreen)(self.window.as_ptr(), on);
        }
    }

    pub fn is_full_screen(&self) -> bool {
        self.flags() & SDL_WINDOW_FULLSCREEN != 0
    }

    /// Keeps the window above those of other programs.
    pub fn set_always_on_top(&self, on: bool) -> Result<(), String> {
        if on && self.api.current_video_driver().as_deref() == Some("wayland") {
            return Err("Wayland leaves it to the desktop which window is on top. \
                 Use the window's own menu there."
                .into());
        }
        if on == self.is_always_on_top() {
            return Ok(());
        }
        // SAFETY: a live window on its owning thread.
        if unsafe { (self.ui.set_window_always_on_top)(self.window.as_ptr(), on) } {
            Ok(())
        } else {
            Err(self.api.last_error())
        }
    }

    pub fn is_always_on_top(&self) -> bool {
        self.flags() & SDL_WINDOW_ALWAYS_ON_TOP != 0
    }

    pub fn set_title(&self, title: &str) {
        let title = CString::new(title.replace('\0', " ")).unwrap_or_default();
        // SAFETY: a live window and a NUL-terminated string, which SDL copies.
        unsafe {
            (self.ui.set_window_title)(self.window.as_ptr(), title.as_ptr());
        }
    }

    pub fn show(&self) {
        // SAFETY: a live window on its owning thread.
        unsafe {
            (self.api.show_window)(self.window.as_ptr());
        }
    }

    pub fn focus(&self) {
        // SAFETY: a live window on its owning thread.
        unsafe {
            (self.ui.raise_window)(self.window.as_ptr());
        }
    }

    /// Sets the pointer's shape. All windows share it, so only the window
    /// under the pointer should.
    pub fn set_cursor(&mut self, cursor: Cursor) {
        CURSORS.with_borrow_mut(|cursors| {
            if cursors.shown == Some(cursor) {
                return;
            }
            cursors.shown = Some(cursor);
            // SAFETY: SDL cursor calls on the owning thread. SDL frees the
            // cursors when video ends.
            unsafe {
                if cursor == Cursor::Hidden {
                    (self.ui.hide_cursor)();
                    return;
                }
                let handle = *cursors
                    .made
                    .entry(cursor)
                    .or_insert_with(|| (self.ui.create_system_cursor)(cursor_number(cursor)));
                if !handle.is_null() {
                    (self.ui.set_cursor)(handle);
                }
                (self.ui.show_cursor)();
            }
        });
    }

    /// Hides the mouse, keeps it in the window and reports it as [`EventKind::MouseMotion`], or
    /// gives it back. Other windows are never disturbed: without the focus it is free.
    pub fn hold_mouse(&self, held: bool) {
        QUEUES.with_borrow_mut(|queues| {
            let Some(queue) = queues.get_mut(&self.id).filter(|q| q.mouse_held != held) else {
                return;
            };
            // SAFETY: a live window on its owning thread. SDL only notes the change here and sends
            // what follows from it as events.
            if unsafe { (self.api.set_window_relative_mouse_mode)(self.window.as_ptr(), held) } {
                queue.mouse_held = held;
            }
        });
    }

    /// Says where text is being typed, or that no text field has the keyboard.
    /// The input method is on only while a caret is given.
    pub fn set_text_area(&mut self, caret: Option<CaretArea>) {
        if self.caret == caret {
            return;
        }
        let window = self.window.as_ptr();
        let (density, _, _) = geometry(self.api, window);
        let coordinates = |pixels: i32| (pixels as f32 / density).round() as c_int;
        // SAFETY: a live window on its owning thread. SDL copies the rectangle.
        unsafe {
            if let Some(area) = caret {
                let rect = SdlRect {
                    x: coordinates(area.x),
                    y: coordinates(area.y),
                    w: coordinates(area.width).max(1),
                    h: coordinates(area.height).max(1),
                };
                (self.ui.set_text_input_area)(window, &rect, 0);
                if self.caret.is_none() {
                    (self.api.start_text_input)(window);
                }
            } else {
                (self.api.stop_text_input)(window);
                (self.ui.set_text_input_area)(window, null(), 0);
            }
        }
        self.caret = caret;
        QUEUES.with_borrow_mut(|queues| {
            if let Some(queue) = queues.get_mut(&self.id) {
                queue.composing = caret.is_some();
            }
        });
    }

    /// Drops text the input method has not finished.
    pub fn cancel_composition(&self) {
        // SAFETY: a live window on its owning thread.
        unsafe {
            (self.ui.clear_composition)(self.window.as_ptr());
        }
    }

    pub fn clipboard_text(&self) -> Option<String> {
        // SAFETY: SDL returns a NUL-terminated copy that we free once.
        unsafe {
            let text = (self.ui.get_clipboard_text)();
            let copy = owned(text);
            (self.api.free)(text.cast());
            copy.filter(|text| !text.is_empty())
        }
    }

    pub fn set_clipboard_text(&self, text: &str) -> Result<(), String> {
        let text = CString::new(text.replace('\0', "")).unwrap_or_default();
        // SAFETY: a NUL-terminated string, which SDL copies.
        if unsafe { (self.ui.set_clipboard_text)(text.as_ptr()) } {
            Ok(())
        } else {
            Err(self.api.last_error())
        }
    }

    /// The text that was selected last in any program. The middle mouse button
    /// pastes it.
    pub fn selected_text(&self) -> Option<String> {
        // SAFETY: SDL returns a NUL-terminated copy that we free once.
        unsafe {
            let text = (self.ui.get_primary_text)();
            let copy = owned(text);
            (self.api.free)(text.cast());
            copy.filter(|text| !text.is_empty())
        }
    }

    /// Offers selected text to other programs, without touching the clipboard.
    pub fn set_selected_text(&self, text: &str) {
        let text = CString::new(text.replace('\0', "")).unwrap_or_default();
        // SAFETY: a NUL-terminated string, which SDL copies. Desktops without
        // this kind of selection refuse, which is fine.
        unsafe {
            (self.ui.set_primary_text)(text.as_ptr());
        }
    }

    /// Files over the window, once the system names them. SDL does so only
    /// after they were let go.
    pub fn hovered_files(&self) -> Vec<String> {
        Vec::new()
    }

    pub fn clipboard_image(&self) -> Option<ClipboardImage> {
        let mut size = 0;
        // SAFETY: SDL returns `size` bytes that we copy and free once.
        unsafe {
            let data = (self.ui.get_clipboard_data)(PNG.as_ptr(), &mut size);
            if data.is_null() {
                return None;
            }
            let bytes = core::slice::from_raw_parts(data.cast::<u8>(), size).to_vec();
            (self.api.free)(data);
            (!bytes.is_empty()).then_some(ClipboardImage::Png(bytes))
        }
    }

    /// Offers a picture to other programs, as a PNG file and as plain pixels.
    /// Linux programs take the PNG.
    pub fn set_clipboard_image(
        &self,
        png: Vec<u8>,
        _width: usize,
        _height: usize,
        _rgba: &[u8],
    ) -> Result<(), String> {
        let userdata = Box::into_raw(Box::new(png)).cast::<c_void>();
        let types = [PNG.as_ptr()];
        // SAFETY: SDL keeps `userdata` until it calls the cleanup function, also
        // when the call fails. It copies the list of types.
        let ok = unsafe {
            (self.ui.set_clipboard_data)(
                clipboard_png,
                free_clipboard_png,
                userdata,
                types.as_ptr(),
                types.len(),
            )
        };
        if ok {
            Ok(())
        } else {
            Err(self.api.last_error())
        }
    }

    /// Shows a finished picture without a graphics card. Not usable once the
    /// window has a GPU surface.
    pub fn present_bgra(&self, bgra: &[u8], width: usize, height: usize) -> Result<(), String> {
        if self.flags() & (SDL_WINDOW_HIDDEN | SDL_WINDOW_MINIMIZED) != 0 {
            return Ok(());
        }
        blit_window_surface(self.api, self.window.as_ptr(), bgra, width, height)
    }
}

unsafe extern "C" fn clipboard_png(
    userdata: *mut c_void,
    mime: *const c_char,
    size: *mut usize,
) -> *const c_void {
    // SAFETY: SDL passes back our live `Vec`, a NUL-terminated type or null,
    // and a writable size.
    unsafe {
        let data = &*userdata.cast::<Vec<u8>>();
        if mime.is_null() || CStr::from_ptr(mime) != PNG {
            *size = 0;
            return null();
        }
        *size = data.len();
        data.as_ptr().cast()
    }
}

unsafe extern "C" fn free_clipboard_png(userdata: *mut c_void) {
    // SAFETY: made by `Box::into_raw` in `set_clipboard_image`, freed once.
    drop(unsafe { Box::from_raw(userdata.cast::<Vec<u8>>()) });
}

/// `SDL_SystemCursor` values.
fn cursor_number(cursor: Cursor) -> c_int {
    match cursor {
        Cursor::Arrow | Cursor::Hidden => 0,
        Cursor::Text => 1,
        Cursor::Wait => 2,
        Cursor::Crosshair => 3,
        Cursor::Progress => 4,
        Cursor::ResizeNwSe => 5,
        Cursor::ResizeNeSw => 6,
        Cursor::ResizeHorizontal => 7,
        Cursor::ResizeVertical => 8,
        Cursor::Move => 9,
        Cursor::NotAllowed => 10,
        Cursor::Hand => 11,
    }
}

impl Drop for UiWindow {
    fn drop(&mut self) {
        QUEUES.with_borrow_mut(|queues| queues.remove(&self.id));
        // SAFETY: the window was created once and is destroyed once.
        unsafe {
            (self.api.destroy_window)(self.window.as_ptr());
        }
    }
}

#[cfg(test)]
#[path = "ui_window_tests.rs"]
mod tests;

//! Linux `DesktopWindow` implementation backed by dynamically loaded SDL3.

use super::keymap::{VK_CONTROL, VK_MENU, VK_SHIFT, sdl_key_to_vk, vk_to_scancodes};
use super::sdl3::{
    SDL_BUTTON_LEFT, SDL_BUTTON_LMASK, SDL_BUTTON_MIDDLE, SDL_BUTTON_MMASK, SDL_BUTTON_RIGHT,
    SDL_BUTTON_RMASK, SDL_EVENT_GAMEPAD_ADDED, SDL_EVENT_GAMEPAD_AXIS_MOTION,
    SDL_EVENT_GAMEPAD_BUTTON_DOWN, SDL_EVENT_GAMEPAD_BUTTON_UP, SDL_EVENT_GAMEPAD_REMAPPED,
    SDL_EVENT_GAMEPAD_REMOVED, SDL_EVENT_KEY_DOWN, SDL_EVENT_KEY_UP, SDL_EVENT_MOUSE_BUTTON_DOWN,
    SDL_EVENT_MOUSE_BUTTON_UP, SDL_EVENT_MOUSE_MOTION, SDL_EVENT_MOUSE_WHEEL, SDL_EVENT_PEN_AXIS,
    SDL_EVENT_PEN_DOWN, SDL_EVENT_PEN_MOTION, SDL_EVENT_PEN_PROXIMITY_IN,
    SDL_EVENT_PEN_PROXIMITY_OUT, SDL_EVENT_PEN_UP, SDL_EVENT_QUIT, SDL_EVENT_TEXT_INPUT,
    SDL_EVENT_WINDOW_CLOSE_REQUESTED, SDL_EVENT_WINDOW_FOCUS_GAINED, SDL_EVENT_WINDOW_FOCUS_LOST,
    SDL_GAMEPAD_AXIS_LEFT_TRIGGER, SDL_GAMEPAD_AXIS_LEFTX, SDL_GAMEPAD_AXIS_LEFTY,
    SDL_GAMEPAD_AXIS_RIGHT_TRIGGER, SDL_GAMEPAD_AXIS_RIGHTX, SDL_GAMEPAD_AXIS_RIGHTY,
    SDL_GAMEPAD_BUTTON_BACK, SDL_GAMEPAD_BUTTON_DPAD_DOWN, SDL_GAMEPAD_BUTTON_DPAD_LEFT,
    SDL_GAMEPAD_BUTTON_DPAD_RIGHT, SDL_GAMEPAD_BUTTON_DPAD_UP, SDL_GAMEPAD_BUTTON_EAST,
    SDL_GAMEPAD_BUTTON_GUIDE, SDL_GAMEPAD_BUTTON_LABEL_A, SDL_GAMEPAD_BUTTON_LABEL_B,
    SDL_GAMEPAD_BUTTON_LABEL_CIRCLE, SDL_GAMEPAD_BUTTON_LABEL_CROSS,
    SDL_GAMEPAD_BUTTON_LABEL_SQUARE, SDL_GAMEPAD_BUTTON_LABEL_TRIANGLE, SDL_GAMEPAD_BUTTON_LABEL_X,
    SDL_GAMEPAD_BUTTON_LABEL_Y, SDL_GAMEPAD_BUTTON_LEFT_SHOULDER, SDL_GAMEPAD_BUTTON_LEFT_STICK,
    SDL_GAMEPAD_BUTTON_NORTH, SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER, SDL_GAMEPAD_BUTTON_RIGHT_STICK,
    SDL_GAMEPAD_BUTTON_SOUTH, SDL_GAMEPAD_BUTTON_START, SDL_GAMEPAD_BUTTON_WEST,
    SDL_GAMEPAD_TYPE_GAMECUBE, SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_LEFT,
    SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_PAIR, SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_RIGHT,
    SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_PRO, SDL_GAMEPAD_TYPE_PS3, SDL_GAMEPAD_TYPE_PS4,
    SDL_GAMEPAD_TYPE_PS5, SDL_GAMEPAD_TYPE_STEAM, SDL_GAMEPAD_TYPE_XBOX360,
    SDL_GAMEPAD_TYPE_XBOXONE, SDL_INIT_GAMEPAD, SDL_INIT_LOCK, SDL_KMOD_ALT, SDL_KMOD_CTRL,
    SDL_KMOD_SHIFT, SDL_MOUSEWHEEL_FLIPPED, SDL_PEN_AXIS_PRESSURE, SDL_PEN_AXIS_ROTATION,
    SDL_PEN_AXIS_XTILT, SDL_PEN_AXIS_YTILT, SDL_PEN_INPUT_DOWN, SDL_PEN_MOUSEID,
    SDL_PIXELFORMAT_ABGR8888, SDL_PIXELFORMAT_ARGB8888, SDL_PIXELFORMAT_BGRA8888,
    SDL_PIXELFORMAT_BGRX32, SDL_PIXELFORMAT_BGRX8888, SDL_PIXELFORMAT_RGBA8888,
    SDL_PIXELFORMAT_RGBX8888, SDL_PIXELFORMAT_UNKNOWN, SDL_PIXELFORMAT_XBGR8888,
    SDL_PIXELFORMAT_XRGB8888, SDL_PROP_WINDOW_WAYLAND_DISPLAY_POINTER,
    SDL_PROP_WINDOW_WAYLAND_SURFACE_POINTER, SDL_PROP_WINDOW_X11_DISPLAY_POINTER,
    SDL_PROP_WINDOW_X11_SCREEN_NUMBER, SDL_PROP_WINDOW_X11_WINDOW_NUMBER, SDL_SURFACE_LOCK_NEEDED,
    SDL_WINDOW_HIDDEN, SDL_WINDOW_INPUT_FOCUS, SDL_WINDOW_MINIMIZED, SDL_WINDOW_OCCLUDED, Sdl3Api,
    SdlEvent, SdlGamepad, SdlGamepadAxisEvent, SdlGamepadButtonEvent, SdlKeyboardEvent,
    SdlMouseButtonEvent, SdlMouseMotionEvent, SdlMouseWheelEvent, SdlPenAxisEvent,
    SdlPenMotionEvent, SdlPenProximityEvent, SdlPenTouchEvent, SdlSurface, SdlVideoRuntime,
    SdlWindow, acquire_video_runtime,
};
use crate::desktop::{DesktopEvent, DesktopPlacement, DesktopWindowOptions, NativeWindowHandle};
use crate::events::{GamepadAxis, GamepadButton, MouseButton};
use crate::gamepad::{GamepadFace, GamepadKind, GamepadModel};
use crate::latency::{Clock, QpcClock};
use crate::pen::{PenPhase, PenSample, PenTimeSource, normalize_pen_rotation_degrees};
use core::ffi::{CStr, c_int};
use std::cell::{Cell, RefCell};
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
    rotation: u16,
}

impl Default for PenTrackState {
    fn default() -> Self {
        Self {
            down: false,
            pressure: 1.0,
            tilt_x: 0,
            tilt_y: 0,
            rotation: 0,
        }
    }
}

fn sdl_gamepad_axis(axis: u8) -> Option<GamepadAxis> {
    match axis {
        SDL_GAMEPAD_AXIS_LEFTX => Some(GamepadAxis::LeftX),
        SDL_GAMEPAD_AXIS_LEFTY => Some(GamepadAxis::LeftY),
        SDL_GAMEPAD_AXIS_RIGHTX => Some(GamepadAxis::RightX),
        SDL_GAMEPAD_AXIS_RIGHTY => Some(GamepadAxis::RightY),
        SDL_GAMEPAD_AXIS_LEFT_TRIGGER => Some(GamepadAxis::LeftTrigger),
        SDL_GAMEPAD_AXIS_RIGHT_TRIGGER => Some(GamepadAxis::RightTrigger),
        _ => None,
    }
}

fn sdl_gamepad_button(button: u8) -> Option<GamepadButton> {
    match button {
        SDL_GAMEPAD_BUTTON_SOUTH => Some(GamepadButton::South),
        SDL_GAMEPAD_BUTTON_EAST => Some(GamepadButton::East),
        SDL_GAMEPAD_BUTTON_WEST => Some(GamepadButton::West),
        SDL_GAMEPAD_BUTTON_NORTH => Some(GamepadButton::North),
        SDL_GAMEPAD_BUTTON_BACK => Some(GamepadButton::Back),
        SDL_GAMEPAD_BUTTON_GUIDE => Some(GamepadButton::Guide),
        SDL_GAMEPAD_BUTTON_START => Some(GamepadButton::Start),
        SDL_GAMEPAD_BUTTON_LEFT_STICK => Some(GamepadButton::LeftStick),
        SDL_GAMEPAD_BUTTON_RIGHT_STICK => Some(GamepadButton::RightStick),
        SDL_GAMEPAD_BUTTON_LEFT_SHOULDER => Some(GamepadButton::LeftShoulder),
        SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER => Some(GamepadButton::RightShoulder),
        SDL_GAMEPAD_BUTTON_DPAD_UP => Some(GamepadButton::DPadUp),
        SDL_GAMEPAD_BUTTON_DPAD_DOWN => Some(GamepadButton::DPadDown),
        SDL_GAMEPAD_BUTTON_DPAD_LEFT => Some(GamepadButton::DPadLeft),
        SDL_GAMEPAD_BUTTON_DPAD_RIGHT => Some(GamepadButton::DPadRight),
        _ => None,
    }
}

// SDL has one process-wide queue. Only the video owner can poll it, so the
// registry lives on that thread. Never retain an SDL-owned text pointer.
thread_local! {
    static QUEUES: RefCell<HashMap<u32, Vec<PendingEvent>>> = RefCell::default();
    static GAMEPADS: RefCell<HashMap<u32, NonNull<SdlGamepad>>> = RefCell::default();
}

fn gamepad_face(label: c_int) -> Option<GamepadFace> {
    Some(match label {
        SDL_GAMEPAD_BUTTON_LABEL_A => GamepadFace::A,
        SDL_GAMEPAD_BUTTON_LABEL_B => GamepadFace::B,
        SDL_GAMEPAD_BUTTON_LABEL_X => GamepadFace::X,
        SDL_GAMEPAD_BUTTON_LABEL_Y => GamepadFace::Y,
        SDL_GAMEPAD_BUTTON_LABEL_CROSS => GamepadFace::Cross,
        SDL_GAMEPAD_BUTTON_LABEL_CIRCLE => GamepadFace::Circle,
        SDL_GAMEPAD_BUTTON_LABEL_SQUARE => GamepadFace::Square,
        SDL_GAMEPAD_BUTTON_LABEL_TRIANGLE => GamepadFace::Triangle,
        _ => return None,
    })
}

/// What SDL knows of a gamepad: its type and what is on the lower, right, left and upper button.
fn gamepad_kind(r#type: c_int, labels: [c_int; 4]) -> GamepadKind {
    let model = match r#type {
        SDL_GAMEPAD_TYPE_XBOX360 => GamepadModel::Xbox360,
        SDL_GAMEPAD_TYPE_XBOXONE => GamepadModel::Xbox,
        SDL_GAMEPAD_TYPE_PS3 => GamepadModel::PlayStation3,
        SDL_GAMEPAD_TYPE_PS4 => GamepadModel::PlayStation4,
        SDL_GAMEPAD_TYPE_PS5 => GamepadModel::PlayStation5,
        SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_PRO | SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_PAIR => {
            GamepadModel::Switch
        }
        // SDL's letters are those of an upright controller, but one alone is held on its side.
        SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_LEFT
        | SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_RIGHT => return GamepadModel::JoyCon.into(),
        SDL_GAMEPAD_TYPE_GAMECUBE => GamepadModel::GameCube,
        SDL_GAMEPAD_TYPE_STEAM => GamepadModel::Steam,
        _ => GamepadModel::Other,
    };
    let [Some(a), Some(b), Some(c), Some(d)] = labels.map(gamepad_face) else {
        return GamepadKind { model, faces: None };
    };
    let faces = [a, b, c, d];
    // The letters of an Xbox are also what SDL says of a gamepad that it does not know.
    let guess = model == GamepadModel::Other
        && faces
            == [
                GamepadFace::A,
                GamepadFace::B,
                GamepadFace::X,
                GamepadFace::Y,
            ];
    GamepadKind {
        model,
        faces: (!guess).then_some(faces),
    }
}

/// Every window hears of every gamepad.
fn announce_gamepad(
    api: &Sdl3Api,
    which: u32,
    gamepad: NonNull<SdlGamepad>,
    queues: &mut HashMap<u32, Vec<PendingEvent>>,
) {
    let kind = open_gamepad_kind(api, gamepad);
    for queue in queues.values_mut() {
        queue.push(PendingEvent::GamepadConnected(which, kind));
    }
}

fn open_gamepad_kind(api: &Sdl3Api, gamepad: NonNull<SdlGamepad>) -> GamepadKind {
    let faces = [
        SDL_GAMEPAD_BUTTON_SOUTH,
        SDL_GAMEPAD_BUTTON_EAST,
        SDL_GAMEPAD_BUTTON_WEST,
        SDL_GAMEPAD_BUTTON_NORTH,
    ];
    // SAFETY: Everything in `GAMEPADS` is open, and this is SDL's owning thread.
    unsafe {
        let label = |button| (api.get_gamepad_button_label)(gamepad.as_ptr(), c_int::from(button));
        gamepad_kind((api.get_gamepad_type)(gamepad.as_ptr()), faces.map(label))
    }
}

fn open_connected_gamepads(api: &Sdl3Api) {
    let mut count: c_int = 0;
    // SAFETY: `count` is a valid writable out-pointer on the SDL owning thread.
    let ids = unsafe { (api.get_gamepads)(&mut count) };
    if ids.is_null() {
        return;
    }
    if count > 0 {
        // SAFETY: SDL returned `count` contiguous `SDL_JoystickID` (`u32`) values.
        let slice = unsafe { core::slice::from_raw_parts(ids, count as usize) };
        GAMEPADS.with_borrow_mut(|gamepads| {
            for &which in slice {
                if gamepads.contains_key(&which) {
                    continue;
                }
                // SAFETY: `which` is an SDL joystick instance ID on the owning thread.
                if let Some(gp) = NonNull::new(unsafe { (api.open_gamepad)(which) }) {
                    gamepads.insert(which, gp);
                }
            }
        });
    }
    // SAFETY: `ids` was allocated by `SDL_GetGamepads` and must be released with `SDL_free`.
    unsafe {
        (api.free)(ids.cast());
    }
}

fn close_all_gamepads(api: &Sdl3Api) {
    GAMEPADS.with_borrow_mut(|gamepads| {
        for (_, gp) in gamepads.drain() {
            // SAFETY: `gp` was opened by `SDL_OpenGamepad` on this thread and is closed once.
            unsafe {
                (api.close_gamepad)(gp.as_ptr());
            }
        }
    });
}

enum PendingEvent {
    Close,
    FocusGained,
    KillFocus,
    Key(SdlKeyboardEvent),
    Char(char),
    Motion(SdlMouseMotionEvent, bool),
    Button(SdlMouseButtonEvent, bool),
    Wheel(SdlMouseWheelEvent),
    Proximity(SdlPenProximityEvent),
    Axis(SdlPenAxisEvent),
    Touch(SdlPenTouchEvent),
    PenMotion(SdlPenMotionEvent),
    GamepadAxis(SdlGamepadAxisEvent),
    GamepadButton(SdlGamepadButtonEvent),
    GamepadConnected(u32, GamepadKind),
    GamepadRemoved(u32),
}

fn dispatch_events(api: &Sdl3Api, queues: &mut HashMap<u32, Vec<PendingEvent>>) {
    use PendingEvent::*;
    let mut ev = SdlEvent::zeroed();
    // SAFETY: SDL video is initialized and we are on its owner thread.
    let shift = || unsafe { (api.get_mod_state)() & SDL_KMOD_SHIFT != 0 };
    // SAFETY: ev is writable and polling is confined to the owner.
    while unsafe { (api.poll_event)(&mut ev) } {
        if super::ui_window::take_event(api, &ev) {
            continue;
        }
        // SAFETY: Each union read below matches the tag returned by SDL.
        let (id, event) = unsafe {
            match ev.r#type {
                SDL_EVENT_QUIT => {
                    for queue in queues.values_mut() {
                        queue.push(Close);
                    }
                    continue;
                }
                SDL_EVENT_WINDOW_CLOSE_REQUESTED => (ev.window.window_id, Close),
                SDL_EVENT_WINDOW_FOCUS_GAINED => (ev.window.window_id, FocusGained),
                SDL_EVENT_WINDOW_FOCUS_LOST => (ev.window.window_id, KillFocus),
                SDL_EVENT_KEY_DOWN | SDL_EVENT_KEY_UP => (ev.key.window_id, Key(ev.key)),
                SDL_EVENT_TEXT_INPUT => {
                    let text = ev.text;
                    if let Some(queue) = queues.get_mut(&text.window_id)
                        && !text.text.is_null()
                        // SDL owns this C string until the next poll.
                        && let Ok(s) = CStr::from_ptr(text.text).to_str()
                    {
                        queue.extend(s.chars().filter(|c| (' '..='~').contains(c)).map(Char));
                    }
                    continue;
                }
                SDL_EVENT_MOUSE_MOTION => (ev.motion.window_id, Motion(ev.motion, shift())),
                SDL_EVENT_MOUSE_BUTTON_DOWN | SDL_EVENT_MOUSE_BUTTON_UP => {
                    (ev.button.window_id, Button(ev.button, shift()))
                }
                SDL_EVENT_MOUSE_WHEEL => (ev.wheel.window_id, Wheel(ev.wheel)),
                SDL_EVENT_PEN_PROXIMITY_IN | SDL_EVENT_PEN_PROXIMITY_OUT => {
                    (ev.pproximity.window_id, Proximity(ev.pproximity))
                }
                SDL_EVENT_PEN_AXIS => (ev.paxis.window_id, Axis(ev.paxis)),
                SDL_EVENT_PEN_DOWN | SDL_EVENT_PEN_UP => (ev.ptouch.window_id, Touch(ev.ptouch)),
                SDL_EVENT_PEN_MOTION => (ev.pmotion.window_id, PenMotion(ev.pmotion)),
                SDL_EVENT_GAMEPAD_ADDED | SDL_EVENT_GAMEPAD_REMAPPED => {
                    let which = ev.gdevice.which;
                    GAMEPADS.with_borrow_mut(|gamepads| {
                        if ev.r#type == SDL_EVENT_GAMEPAD_ADDED
                            && !gamepads.contains_key(&which)
                            && let Some(gp) = NonNull::new((api.open_gamepad)(which))
                        {
                            gamepads.insert(which, gp);
                        }
                        if let Some(gp) = gamepads.get(&which) {
                            announce_gamepad(api, which, *gp, queues);
                        }
                    });
                    continue;
                }
                SDL_EVENT_GAMEPAD_REMOVED => {
                    let which = ev.gdevice.which;
                    GAMEPADS.with_borrow_mut(|gamepads| {
                        if let Some(gp) = gamepads.remove(&which) {
                            (api.close_gamepad)(gp.as_ptr());
                            for queue in queues.values_mut() {
                                queue.push(GamepadRemoved(which));
                            }
                        }
                    });
                    continue;
                }
                SDL_EVENT_GAMEPAD_AXIS_MOTION => {
                    let gaxis = ev.gaxis;
                    for queue in queues.values_mut() {
                        queue.push(GamepadAxis(gaxis));
                    }
                    continue;
                }
                SDL_EVENT_GAMEPAD_BUTTON_DOWN | SDL_EVENT_GAMEPAD_BUTTON_UP => {
                    let gbutton = ev.gbutton;
                    for queue in queues.values_mut() {
                        queue.push(GamepadButton(gbutton));
                    }
                    continue;
                }
                _ => continue,
            }
        };
        if let Some(queue) = queues.get_mut(&id) {
            queue.push(event);
        }
    }
}

/// Moves everything in SDL's queue to the windows it belongs to.
pub(super) fn pump_sdl(api: &Sdl3Api) {
    QUEUES.with_borrow_mut(|queues| dispatch_events(api, queues));
}

/// Linux SDL3 implementation of `window_input::desktop::DesktopWindow`.
///
/// Open, pump and destroy windows on the process main thread (`!Send`, `!Sync`).
/// The first successful video initialization permanently binds SDL to that
/// thread, even after the last window closes. Ownership cannot be transferred.
pub struct LinuxDesktopWindow {
    api: &'static Sdl3Api,
    window: NonNull<SdlWindow>,
    window_id: u32,
    width: usize,
    height: usize,
    clock: QpcClock,
    sdl_origin_ns: u64,
    last_pen_t0_us: u64,
    gamepad_init: bool,
    close_requested: bool,
    focused: bool,
    direct_pen: Cell<bool>,
    text_input_active: Cell<bool>,
    mouse_held: Cell<bool>,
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
        let api = rt.api()?;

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

        // Best-effort gamepad subsystem initialization; never fail window creation if unavailable.
        let gamepad_init = SDL_INIT_LOCK.lock().ok().is_some_and(|_guard| {
            // SAFETY: Protected by `SDL_INIT_LOCK` on the SDL owning thread.
            unsafe { (api.init_sub_system)(SDL_INIT_GAMEPAD) }
        });
        if gamepad_init {
            open_connected_gamepads(api);
        }

        // SAFETY: `window` is a valid live SDL_Window owned by this thread.
        let focused =
            (unsafe { (api.get_window_flags)(window.as_ptr()) } & SDL_WINDOW_INPUT_FOCUS) != 0;

        // Gamepads that other windows know already are not announced again by SDL.
        let connected = GAMEPADS.with_borrow(|gamepads| {
            let event = |(which, gp): (&u32, &NonNull<SdlGamepad>)| {
                PendingEvent::GamepadConnected(*which, open_gamepad_kind(api, *gp))
            };
            gamepads.iter().map(event).collect()
        });
        QUEUES.with_borrow_mut(|queues| queues.insert(window_id, connected));
        Ok(Self {
            api,
            window,
            window_id,
            width,
            height,
            clock,
            sdl_origin_ns,
            last_pen_t0_us: 0,
            gamepad_init,
            close_requested: false,
            focused,
            direct_pen: Cell::new(false),
            text_input_active: Cell::new(false),
            mouse_held: Cell::new(false),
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

    /// Current drawable size in pixels, or `None` while nothing of the window can be seen
    /// (hidden, minimised or fully covered). Swapchains follow this rather than [`Self::width`]
    /// and [`Self::height`], which stay at the size the window was opened with.
    pub fn drawable_size(&self) -> Option<(u32, u32)> {
        let api = self.api;
        // SAFETY: `self.window` is a valid live SDL_Window owned by this thread.
        let flags = unsafe { (api.get_window_flags)(self.window.as_ptr()) };
        if flags & (SDL_WINDOW_HIDDEN | SDL_WINDOW_MINIMIZED | SDL_WINDOW_OCCLUDED) != 0 {
            return None;
        }
        let (mut w, mut h) = (0, 0);
        // SAFETY: the window is live and both out-pointers are writable.
        let ok = unsafe { (api.get_window_size_in_pixels)(self.window.as_ptr(), &mut w, &mut h) };
        (ok && w > 0 && h > 0).then_some((w as u32, h as u32))
    }

    /// Let the user resize and maximise a window opened at a fixed size. Only for hosts whose
    /// renderer follows [`Self::drawable_size`]; software presentation keeps the opened size.
    pub fn allow_resize(&self) {
        let (min_w, min_h) = (self.width.min(320) as c_int, self.height.min(180) as c_int);
        let (api, window) = (self.api, self.window.as_ptr());
        // SAFETY: `self.window` is a valid live SDL_Window owned by this thread. A zero maximum
        // removes the limit.
        unsafe {
            let _ = (api.set_window_minimum_size)(window, min_w, min_h);
            let _ = (api.set_window_maximum_size)(window, 0, 0);
            let _ = (api.set_window_resizable)(window, true);
        }
    }

    /// Return the current native Wayland or Xlib handles for GPU surface creation.
    /// Reacquire them after software presentation, which may recreate the
    /// native window when SDL initializes the framebuffer.
    pub fn native_handle(&self) -> NativeWindowHandle {
        native_window_handle(self.api, self.window.as_ptr())
    }

    /// Return the active windowing backend name (`"wayland"`, `"x11"`, or `"dummy"` in headless tests).
    pub fn backend_name(&self) -> &'static str {
        match self.api.current_video_driver().as_deref() {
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
        let api = self.api;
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

    /// Hides the mouse, keeps it in the window and reports it as [`DesktopEvent::MouseMotion`],
    /// or gives it back. Other windows are never disturbed: without the focus it is free.
    pub fn hold_mouse(&self, held: bool) {
        if self.mouse_held.get() == held {
            return;
        }
        // SAFETY: `self.window` is a valid live SDL_Window owned by this thread.
        if unsafe { (self.api.set_window_relative_mouse_mode)(self.window.as_ptr(), held) } {
            self.mouse_held.set(held);
        }
    }

    /// Record that a GPU swapchain (`wgpu::Surface`) has been created for this window, permanently
    /// disabling SDL software `present_bgra` to prevent competing surface buffer attachments (R9).
    pub fn mark_gpu_surface_created(&self) {
        self.gpu_surface_created.set(true);
    }

    /// Filter promoted mouse events locally. Changing SDL_PEN_MOUSE_EVENTS
    /// here would also disable mouse input for sibling windows.
    pub fn enable_direct_pen(&self) {
        self.direct_pen.set(true);
    }

    /// Canonical library loaded by the SDK's SDL3 runtime.
    pub fn sdl_library_path(&self) -> &std::path::Path {
        self.api.library_path()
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

    /// True while this window currently holds desktop input focus.
    pub fn has_focus(&self) -> bool {
        // SAFETY: `self.window` is a valid live SDL_Window owned by this thread.
        let sdl_focused = (unsafe { (self.api.get_window_flags)(self.window.as_ptr()) }
            & SDL_WINDOW_INPUT_FOCUS)
            != 0;
        self.focused && sdl_focused
    }

    /// True while this window has keyboard focus and the specified Win32 VK is held down.
    pub fn is_foreground_key_down(&self, vk: i32) -> bool {
        let api = self.api;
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

    /// Map an SDL nanosecond monotonic timestamp onto this window's monotonic microsecond origin.
    fn map_event_timestamp_us(&self, event_ns: u64, dispatch_us: u64) -> Option<u64> {
        if event_ns == 0 {
            return None;
        }
        let delta_ns = event_ns.checked_sub(self.sdl_origin_ns)?;
        let us = delta_ns / 1_000;
        (us <= dispatch_us).then_some(us)
    }

    fn event_timestamp_us(&self, event_ns: u64) -> u64 {
        let dispatch_us = self.clock.now_us();
        self.map_event_timestamp_us(event_ns, dispatch_us)
            .unwrap_or(dispatch_us)
    }

    /// Resolve a monotonically non-decreasing Linux pen timestamp on this window's monotonic clock.
    /// Falls back to dispatch monotonic time when the SDL timestamp is missing, out of bounds,
    /// or regresses behind a previously emitted pen sample on this window.
    fn pen_timestamp_us(&mut self, event_ns: u64) -> (u64, PenTimeSource) {
        let dispatch_us = self.clock.now_us();
        let floor_us = self.last_pen_t0_us;
        match self.map_event_timestamp_us(event_ns, dispatch_us) {
            Some(us) if us >= floor_us => {
                self.last_pen_t0_us = us;
                (us, PenTimeSource::LinuxMonotonic)
            }
            _ => {
                let fallback_us = dispatch_us.max(floor_us);
                self.last_pen_t0_us = fallback_us;
                (fallback_us, PenTimeSource::DispatchMonotonic)
            }
        }
    }

    pub fn pump_events(&mut self) -> Vec<DesktopEvent> {
        let pending = QUEUES.with_borrow_mut(|queues| {
            dispatch_events(self.api, queues);
            std::mem::take(
                queues
                    .get_mut(&self.window_id)
                    .expect("registered SDL window"),
            )
        });
        let mut out = Vec::with_capacity(pending.len());
        for event in pending {
            self.translate_event(event, &mut out);
        }
        out
    }

    fn translate_event(&mut self, event: PendingEvent, out: &mut Vec<DesktopEvent>) {
        use PendingEvent::*;
        match event {
            Close => {
                self.close_requested = true;
                out.push(DesktopEvent::Close);
            }
            FocusGained => self.focused = true,
            KillFocus => {
                self.focused = false;
                out.push(DesktopEvent::KillFocus);
            }
            Char(ch) => out.push(DesktopEvent::Char(ch)),
            Key(k) => {
                let Some(vk) = sdl_key_to_vk(k.scancode, k.key) else {
                    return;
                };
                if k.r#type == SDL_EVENT_KEY_DOWN {
                    out.push(DesktopEvent::KeyDown {
                        vk,
                        is_repeat: k.repeat,
                        ctrl: (k.r#mod & SDL_KMOD_CTRL) != 0,
                        shift: (k.r#mod & SDL_KMOD_SHIFT) != 0,
                        t0_us: self.event_timestamp_us(k.timestamp),
                    });
                } else {
                    out.push(DesktopEvent::KeyUp { vk });
                }
            }
            Motion(m, shift) => {
                if self.direct_pen.get() && m.which == SDL_PEN_MOUSEID {
                    return;
                }
                if self.mouse_held.get() {
                    let (dx, dy) = (m.xrel, m.yrel);
                    out.push(DesktopEvent::MouseMotion { dx, dy });
                    return;
                }
                out.push(DesktopEvent::MouseMove {
                    x: m.x.round() as i32,
                    y: m.y.round() as i32,
                    lbutton: (m.state & SDL_BUTTON_LMASK) != 0,
                    rbutton: (m.state & SDL_BUTTON_RMASK) != 0,
                    mbutton: (m.state & SDL_BUTTON_MMASK) != 0,
                    shift,
                    t0_us: self.event_timestamp_us(m.timestamp),
                });
            }
            Button(b, shift) => {
                if self.direct_pen.get() && b.which == SDL_PEN_MOUSEID {
                    return;
                }
                let button = match b.button {
                    SDL_BUTTON_LEFT => MouseButton::Left,
                    SDL_BUTTON_MIDDLE => MouseButton::Middle,
                    SDL_BUTTON_RIGHT => MouseButton::Right,
                    _ => return,
                };
                out.push(DesktopEvent::MouseButton {
                    button,
                    down: b.r#type == SDL_EVENT_MOUSE_BUTTON_DOWN,
                    x: b.x.round() as i32,
                    y: b.y.round() as i32,
                    shift,
                    t0_us: self.event_timestamp_us(b.timestamp),
                });
            }
            Wheel(w) => {
                if self.direct_pen.get() && w.which == SDL_PEN_MOUSEID {
                    return;
                }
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
            Proximity(p) => {
                if p.r#type == SDL_EVENT_PEN_PROXIMITY_IN {
                    self.pens.entry(p.which).or_default();
                } else if self.pens.remove(&p.which).is_some_and(|prev| prev.down) {
                    let (t0_us, source) = self.pen_timestamp_us(p.timestamp);
                    out.push(DesktopEvent::Pen(PenSample {
                        id: p.which,
                        phase: PenPhase::Cancel,
                        x: 0,
                        y: 0,
                        pressure: 0.0,
                        tilt_x: 0,
                        tilt_y: 0,
                        rotation: 0,
                        t0_us,
                        source,
                    }));
                }
            }
            Axis(a) => {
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
                    SDL_PEN_AXIS_ROTATION => {
                        if let Some(rot) = normalize_pen_rotation_degrees(a.value) {
                            state.rotation = rot;
                        }
                    }
                    _ => {}
                }
                if state.down && (a.pen_state & SDL_PEN_INPUT_DOWN) != 0 {
                    let sample_state = *state;
                    let (t0_us, source) = self.pen_timestamp_us(a.timestamp);
                    out.push(DesktopEvent::Pen(PenSample {
                        id: a.which,
                        phase: PenPhase::Move,
                        x: a.x.round() as i32,
                        y: a.y.round() as i32,
                        pressure: sample_state.pressure,
                        tilt_x: sample_state.tilt_x,
                        tilt_y: sample_state.tilt_y,
                        rotation: sample_state.rotation,
                        t0_us,
                        source,
                    }));
                }
            }
            Touch(p) => {
                let down = p.r#type == SDL_EVENT_PEN_DOWN;
                let state = if down {
                    self.pens.entry(p.which).or_default()
                } else if let Some(state) = self.pens.get_mut(&p.which) {
                    state
                } else {
                    return;
                };
                if state.down == down {
                    return;
                }
                state.down = down;
                let state = *state;
                let (t0_us, source) = self.pen_timestamp_us(p.timestamp);
                out.push(DesktopEvent::Pen(PenSample {
                    id: p.which,
                    phase: if down { PenPhase::Down } else { PenPhase::Up },
                    x: p.x.round() as i32,
                    y: p.y.round() as i32,
                    pressure: if down { state.pressure } else { 0.0 },
                    tilt_x: state.tilt_x,
                    tilt_y: state.tilt_y,
                    rotation: state.rotation,
                    t0_us,
                    source,
                }));
            }
            PenMotion(p) => {
                let Some(state) = self.pens.get(&p.which).copied() else {
                    return;
                };
                if !state.down || (p.pen_state & SDL_PEN_INPUT_DOWN) == 0 {
                    return;
                }
                let (t0_us, source) = self.pen_timestamp_us(p.timestamp);
                out.push(DesktopEvent::Pen(PenSample {
                    id: p.which,
                    phase: PenPhase::Move,
                    x: p.x.round() as i32,
                    y: p.y.round() as i32,
                    pressure: state.pressure,
                    tilt_x: state.tilt_x,
                    tilt_y: state.tilt_y,
                    rotation: state.rotation,
                    t0_us,
                    source,
                }));
            }
            GamepadAxis(a) => {
                let Some(axis) = sdl_gamepad_axis(a.axis) else {
                    return;
                };
                out.push(DesktopEvent::GamepadAxis {
                    gamepad: a.which,
                    axis,
                    value: a.value,
                    normalized: axis.normalize(a.value),
                    t0_us: self.event_timestamp_us(a.timestamp),
                });
            }
            GamepadButton(b) => {
                let Some(button) = sdl_gamepad_button(b.button) else {
                    return;
                };
                out.push(DesktopEvent::GamepadButton {
                    gamepad: b.which,
                    button,
                    down: b.r#type == SDL_EVENT_GAMEPAD_BUTTON_DOWN,
                    t0_us: self.event_timestamp_us(b.timestamp),
                });
            }
            GamepadConnected(gamepad, kind) => {
                out.push(DesktopEvent::GamepadConnected { gamepad, kind });
            }
            GamepadRemoved(gamepad) => out.push(DesktopEvent::GamepadRemoved { gamepad }),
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

        let api = self.api;
        // SAFETY: `self.window` is a valid live SDL_Window owned by this thread.
        let flags = unsafe { (api.get_window_flags)(self.window.as_ptr()) };
        if (flags & (SDL_WINDOW_HIDDEN | SDL_WINDOW_MINIMIZED)) != 0 {
            return Ok(());
        }

        blit_window_surface(api, self.window.as_ptr(), bgra_bytes, width, height)
    }

    #[cfg(test)]
    pub(crate) fn window_id(&self) -> u32 {
        self.window_id
    }
}

/// The Wayland or X11 handles of a live window on SDL's owning thread.
pub(super) fn native_window_handle(api: &Sdl3Api, window: *mut SdlWindow) -> NativeWindowHandle {
    // SAFETY: the caller passes a live SDL_Window owned by this thread.
    let props = unsafe { (api.get_window_properties)(window) };
    match api.current_video_driver().as_deref() {
        Some("wayland") => {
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
        Some("x11") => {
            // SAFETY: `props` is a valid SDL_PropertiesID and property names are static C strings.
            let (display, window, screen) = unsafe {
                (
                    (api.get_pointer_property)(
                        props,
                        SDL_PROP_WINDOW_X11_DISPLAY_POINTER.as_ptr(),
                        null_mut(),
                    ),
                    (api.get_number_property)(props, SDL_PROP_WINDOW_X11_WINDOW_NUMBER.as_ptr(), 0)
                        as u64,
                    (api.get_number_property)(props, SDL_PROP_WINDOW_X11_SCREEN_NUMBER.as_ptr(), 0)
                        as i32,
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

/// Copies BGRA rows to a live window without a GPU surface, on SDL's owning
/// thread.
pub(super) fn blit_window_surface(
    api: &Sdl3Api,
    window: *mut SdlWindow,
    bgra_bytes: &[u8],
    width: usize,
    height: usize,
) -> Result<(), String> {
    if Some(bgra_bytes.len()) != width.checked_mul(height).and_then(|n| n.checked_mul(4)) {
        return Err(format!(
            "framebuffer is {} bytes, not {width}x{height} pixels",
            bgra_bytes.len()
        ));
    }
    // SAFETY: the caller passes a live window without a GPU surface.
    let surf_ptr = unsafe { (api.get_window_surface)(window) };
    if surf_ptr.is_null() {
        return Err(format!("SDL_GetWindowSurface failed: {}", api.last_error()));
    }

    {
        // SAFETY: Read only the flags before locking. SDL_LockSurface
        // may update flags, pitch and the pixel pointer.
        let needs_lock = unsafe { (*surf_ptr).flags } & SDL_SURFACE_LOCK_NEEDED != 0;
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

        // SAFETY: SDL owns this live surface. Snapshot its plain fields
        // after locking and hold no references across SDL calls.
        let surf = unsafe { surf_ptr.read() };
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

        // SAFETY: SDL provides height rows for this locked window surface.
        unsafe { write_pixels(api, &surf, bgra_bytes, width, height) }?;
    }

    // SAFETY: `window` is live and its surface is unlocked before update.
    if !unsafe { (api.update_window_surface)(window) } {
        return Err(format!(
            "SDL_UpdateWindowSurface failed: {}",
            api.last_error()
        ));
    }
    Ok(())
}

/// # Safety
/// The validated source and writable surface must cover width × height
/// pixels, be disjoint, and remain live for the entire call.
unsafe fn write_pixels(
    api: &Sdl3Api,
    surf: &SdlSurface,
    bgra_bytes: &[u8],
    width: usize,
    height: usize,
) -> Result<(), String> {
    let row_bytes = width * 4;
    let dst_pitch = surf.pitch as usize;
    if dst_pitch < row_bytes {
        return Err(format!(
            "SDL window surface pitch {} < row bytes {}",
            dst_pitch, row_bytes
        ));
    }

    match surf.format {
        SDL_PIXELFORMAT_XRGB8888 | SDL_PIXELFORMAT_ARGB8888 if cfg!(target_endian = "little") => {
            let dst_base = surf.pixels.cast::<u8>();
            for row in 0..height {
                let src_row = &bgra_bytes[row * row_bytes..(row + 1) * row_bytes];
                // SAFETY: `row < height`, `dst_pitch >= row_bytes`, and `surf.pixels`
                // points to `height * dst_pitch` writable bytes while locked.
                let dst_row = unsafe {
                    core::slice::from_raw_parts_mut(dst_base.add(row * dst_pitch), row_bytes)
                };
                dst_row.copy_from_slice(src_row);
                for px in dst_row.as_chunks_mut::<4>().0 {
                    px[3] = 0xFF;
                }
            }
        }
        SDL_PIXELFORMAT_XRGB8888
        | SDL_PIXELFORMAT_ARGB8888
        | SDL_PIXELFORMAT_ABGR8888
        | SDL_PIXELFORMAT_XBGR8888
        | SDL_PIXELFORMAT_RGBA8888
        | SDL_PIXELFORMAT_RGBX8888
        | SDL_PIXELFORMAT_BGRA8888
        | SDL_PIXELFORMAT_BGRX8888 => {
            // BGRX32 tells SDL to ignore source alpha and supply 255
            // when converting to a destination with alpha.
            // SAFETY: Source and destination buffers match `width x height` and pitches.
            let ok = unsafe {
                (api.convert_pixels)(
                    width as c_int,
                    height as c_int,
                    SDL_PIXELFORMAT_BGRX32,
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
    Ok(())
}

impl Drop for LinuxDesktopWindow {
    fn drop(&mut self) {
        let api = self.api;
        let last_window = QUEUES.with_borrow_mut(|queues| {
            queues.remove(&self.window_id);
            queues.is_empty()
        });
        if last_window {
            close_all_gamepads(api);
        }
        if self.gamepad_init
            && let Ok(_guard) = SDL_INIT_LOCK.lock()
        {
            // SAFETY: Protected by `SDL_INIT_LOCK`; balances `SDL_InitSubSystem(SDL_INIT_GAMEPAD)`.
            unsafe {
                (api.quit_sub_system)(SDL_INIT_GAMEPAD);
            }
        }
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
        SDL_KMOD_LCTRL, SDL_KMOD_LSHIFT, SDL_MOUSEWHEEL_NORMAL, SdlGamepadAxisEvent,
        SdlGamepadButtonEvent, SdlGamepadDeviceEvent, SdlKeyboardEvent, SdlMouseButtonEvent,
        SdlMouseMotionEvent, SdlMouseWheelEvent, SdlPenAxisEvent, SdlPenMotionEvent,
        SdlPenProximityEvent, SdlPenTouchEvent, SdlTextInputEvent, SdlWindowEvent,
        test_support::{SdlVirtualJoystickDesc, on_dummy_sdl_thread},
    };

    fn push_event(api: &Sdl3Api, mut ev: SdlEvent) {
        // SAFETY: `ev` is an initialized `SdlEvent` pushed on the SDL owning thread.
        let pushed = unsafe { (api.push_event)(&mut ev) };
        assert!(pushed, "SDL_PushEvent failed: {}", api.last_error());
    }

    fn open_window(
        rt: &'static SdlVideoRuntime,
        placement: DesktopPlacement,
    ) -> LinuxDesktopWindow {
        LinuxDesktopWindow::open_with_runtime(rt, c"DummyTest", 64, 48, placement).unwrap()
    }

    fn open_dummy_window(
        rt: &'static SdlVideoRuntime,
        placement: DesktopPlacement,
    ) -> LinuxDesktopWindow {
        let mut win = open_window(rt, placement);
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
            let api = rt.api().unwrap();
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
            let api = rt.api().unwrap();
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
                device_type: 0,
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
                pen_state: 0,
                device_type: 0,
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
                    device_type: 0,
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
                device_type: 0,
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
                pen_state: 0,
                device_type: 0,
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
                    assert_eq!(sample.source, PenTimeSource::LinuxMonotonic);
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

    #[test]
    fn sibling_input_survives_polling_and_quit_reaches_both_windows() {
        on_dummy_sdl_thread(|rt| {
            let api = rt.api().unwrap();
            let mut first = open_dummy_window(rt, DesktopPlacement::Minimised);
            let mut second = open_dummy_window(rt, DesktopPlacement::Minimised);
            first.enable_direct_pen();
            let text = CString::new("xy").unwrap();
            let mut ev = SdlEvent::zeroed();
            ev.text = SdlTextInputEvent {
                r#type: SDL_EVENT_TEXT_INPUT,
                reserved: 0,
                timestamp: 1,
                window_id: second.window_id(),
                text: text.as_ptr(),
            };
            push_event(api, ev);
            for window_id in [first.window_id(), second.window_id()] {
                ev.motion = SdlMouseMotionEvent {
                    r#type: SDL_EVENT_MOUSE_MOTION,
                    reserved: 0,
                    timestamp: 2,
                    window_id,
                    which: SDL_PEN_MOUSEID,
                    state: 0,
                    x: 7.,
                    y: 8.,
                    xrel: 0.,
                    yrel: 0.,
                };
                push_event(api, ev);
            }
            ev.common = crate::linux::sdl3::SdlCommonEvent {
                r#type: SDL_EVENT_QUIT,
                reserved: 0,
                timestamp: 3,
            };
            push_event(api, ev);
            assert_eq!(first.pump_events(), [DesktopEvent::Close]);
            drop(text);
            drop(first);
            assert!(matches!(
                second.pump_events().as_slice(),
                [
                    DesktopEvent::Char('x'),
                    DesktopEvent::Char('y'),
                    DesktopEvent::MouseMove { x: 7, y: 8, .. },
                    DesktopEvent::Close
                ]
            ));
            assert!(second.close_requested());
            assert!(second.pump_events().is_empty());
        });
    }

    #[test]
    fn pen_stroke_requires_down_and_ends_once() {
        on_dummy_sdl_thread(|rt| {
            let api = rt.api().unwrap();
            let mut win = open_dummy_window(rt, DesktopPlacement::Minimised);
            win.enable_direct_pen();
            let window_id = win.window_id();
            let touch = |down| {
                let mut ev = SdlEvent::zeroed();
                ev.ptouch = SdlPenTouchEvent {
                    r#type: if down {
                        SDL_EVENT_PEN_DOWN
                    } else {
                        SDL_EVENT_PEN_UP
                    },
                    reserved: 0,
                    timestamp: 1,
                    window_id,
                    which: 42,
                    pen_state: if down { SDL_PEN_INPUT_DOWN } else { 0 },
                    x: 1.,
                    y: 2.,
                    eraser: false,
                    down,
                    device_type: 0,
                };
                push_event(api, ev);
            };
            let motion = || {
                let mut ev = SdlEvent::zeroed();
                ev.pmotion = SdlPenMotionEvent {
                    r#type: SDL_EVENT_PEN_MOTION,
                    reserved: 0,
                    timestamp: 2,
                    window_id,
                    which: 42,
                    pen_state: SDL_PEN_INPUT_DOWN,
                    x: 3.,
                    y: 4.,
                    device_type: 0,
                };
                push_event(api, ev);
                ev.paxis = SdlPenAxisEvent {
                    r#type: SDL_EVENT_PEN_AXIS,
                    reserved: 0,
                    timestamp: 3,
                    window_id,
                    which: 42,
                    pen_state: SDL_PEN_INPUT_DOWN,
                    x: 3.,
                    y: 4.,
                    axis: SDL_PEN_AXIS_PRESSURE,
                    value: 0.25,
                    device_type: 0,
                };
                push_event(api, ev);
            };
            touch(false);
            motion();
            touch(false);
            touch(true);
            touch(true);
            motion();
            touch(false);
            touch(false);
            motion();
            let phases: Vec<_> = win
                .pump_events()
                .into_iter()
                .map(|event| match event {
                    DesktopEvent::Pen(p) => (p.phase, p.pressure),
                    other => panic!("unexpected event {other:?}"),
                })
                .collect();
            assert_eq!(
                phases,
                [
                    (PenPhase::Down, 0.25),
                    (PenPhase::Move, 0.25),
                    (PenPhase::Move, 0.25),
                    (PenPhase::Up, 0.0),
                ]
            );
        });
    }

    #[test]
    fn software_pixels_are_opaque_and_respect_pitch() {
        on_dummy_sdl_thread(|rt| {
            let api = rt.api().unwrap();
            for (format, expected) in [
                (SDL_PIXELFORMAT_ARGB8888, 0xff332211_u32),
                (SDL_PIXELFORMAT_ABGR8888, 0xff112233),
                (SDL_PIXELFORMAT_RGBA8888, 0x332211ff),
                (SDL_PIXELFORMAT_BGRA8888, 0x112233ff),
            ] {
                let mut pixels = [0u32; 4];
                let surf = SdlSurface {
                    flags: 0,
                    format,
                    w: 1,
                    h: 2,
                    pitch: 8,
                    pixels: pixels.as_mut_ptr().cast(),
                    refcount: 1,
                    reserved: null_mut(),
                };
                let src = [0x11, 0x22, 0x33, 0, 0x11, 0x22, 0x33, 0x7f];
                // SAFETY: Two disjoint rows of four input and eight output bytes each.
                unsafe { write_pixels(api, &surf, &src, 1, 2) }.unwrap();
                assert_eq!(pixels, [expected, 0, expected, 0], "format {format:#x}");
            }
        });
    }

    #[test]
    fn a_held_mouse_tells_how_far_it_went() {
        on_dummy_sdl_thread(|rt| {
            let api = rt.api().unwrap();
            let mut win = open_dummy_window(rt, DesktopPlacement::Normal);
            win.pump_events();
            let mut ev = SdlEvent::zeroed();
            ev.motion = SdlMouseMotionEvent {
                r#type: SDL_EVENT_MOUSE_MOTION,
                reserved: 0,
                timestamp: 0,
                window_id: win.window_id,
                which: 1,
                state: 0,
                x: 15.0,
                y: 36.0,
                xrel: 2.5,
                yrel: -400.0,
            };
            for held in [true, true, false, true, false] {
                win.hold_mouse(held);
                assert_eq!(win.mouse_held.get(), held);
                push_event(api, ev);
                let events = win.pump_events();
                let way = DesktopEvent::MouseMotion {
                    dx: 2.5,
                    dy: -400.0,
                };
                assert_eq!(events.contains(&way), held, "{events:?}");
                let place = |e: &DesktopEvent| matches!(e, DesktopEvent::MouseMove { x: 15, .. });
                assert_eq!(events.iter().any(place), !held, "{events:?}");
            }
        });
    }

    #[test]
    fn text_input_toggles_sdl_state_and_is_idempotent() {
        on_dummy_sdl_thread(|rt| {
            let api = rt.api().unwrap();
            let win = open_dummy_window(rt, DesktopPlacement::Normal);
            assert_eq!(win.backend_name(), "dummy");

            let sdl_active = || {
                // SAFETY: `win.window` is a live `SDL_Window` owned by this thread.
                unsafe { (api.text_input_active)(win.window.as_ptr()) }
            };

            // SDL3 starts windows with text input disabled.
            assert!(!sdl_active());
            assert!(!win.text_input_active.get());

            // Idempotent off -> off.
            win.set_text_input(false);
            assert!(!sdl_active());
            assert!(!win.text_input_active.get());

            // Transition off -> on, then idempotent on -> on.
            win.set_text_input(true);
            assert!(sdl_active());
            assert!(win.text_input_active.get());

            win.set_text_input(true);
            assert!(sdl_active());
            assert!(win.text_input_active.get());

            // Transition on -> off, then idempotent off -> off.
            win.set_text_input(false);
            assert!(!sdl_active());
            assert!(!win.text_input_active.get());

            win.set_text_input(false);
            assert!(!sdl_active());
            assert!(!win.text_input_active.get());

            // Re-enable before Drop to exercise the active-teardown stop path.
            win.set_text_input(true);
            assert!(sdl_active());
            assert!(win.text_input_active.get());
            drop(win);
        });
    }

    #[test]
    fn focus_tracks_sdl_flags_and_focus_events_consistently_with_kill_focus() {
        on_dummy_sdl_thread(|rt| {
            let api = rt.api().unwrap();

            // 1. Public DesktopWindow API: Normal dummy window gains input focus on open/show.
            let mut win1 = crate::desktop::DesktopWindow::open(
                "FocusPrimary",
                64,
                48,
                DesktopPlacement::Normal,
                DesktopWindowOptions::default(),
            )
            .unwrap();
            assert_eq!(win1.backend_name(), "dummy");
            assert!(
                win1.has_focus(),
                "Normal dummy window should have SDL_WINDOW_INPUT_FOCUS after show"
            );
            assert!(
                win1.pump_events().is_empty(),
                "initial SDL_EVENT_WINDOW_FOCUS_GAINED should not emit a spurious DesktopEvent"
            );
            assert!(win1.has_focus());

            // 2. Minimised (SDL_WINDOW_HIDDEN) window does not have focus.
            let mut hidden = crate::desktop::DesktopWindow::open(
                "FocusHidden",
                64,
                48,
                DesktopPlacement::Minimised,
                DesktopWindowOptions::default(),
            )
            .unwrap();
            assert!(!hidden.has_focus());
            assert!(hidden.pump_events().is_empty());
            assert!(!hidden.has_focus());
            // Opening a hidden sibling must not steal focus from the visible window.
            assert!(win1.has_focus());
            drop(hidden);

            // 3. Synthetic FOCUS_LOST emits DesktopEvent::KillFocus and clears has_focus(),
            //    even when SDL_PushEvent does not mutate SDL's internal window flags.
            let wid1 = win1.window_id();
            // SAFETY: `SDL_GetTicksNS` has no pointer preconditions.
            let ts = unsafe { (api.get_ticks_ns)() };
            let mut ev = SdlEvent::zeroed();
            ev.window = SdlWindowEvent {
                r#type: SDL_EVENT_WINDOW_FOCUS_LOST,
                reserved: 0,
                timestamp: ts,
                window_id: wid1,
                data1: 0,
                data2: 0,
            };
            push_event(api, ev);
            assert_eq!(win1.pump_events(), [DesktopEvent::KillFocus]);
            assert!(
                !win1.has_focus(),
                "has_focus() must be false after DesktopEvent::KillFocus"
            );

            // 4. Subsequent FOCUS_GAINED restores has_focus() without emitting an event.
            let mut ev = SdlEvent::zeroed();
            ev.window = SdlWindowEvent {
                r#type: SDL_EVENT_WINDOW_FOCUS_GAINED,
                reserved: 0,
                timestamp: ts,
                window_id: wid1,
                data1: 0,
                data2: 0,
            };
            push_event(api, ev);
            assert!(win1.pump_events().is_empty());
            assert!(
                win1.has_focus(),
                "has_focus() must return true after SDL_EVENT_WINDOW_FOCUS_GAINED"
            );

            // 5. Real SDL focus transfer: opening a second Normal window moves SDL_WINDOW_INPUT_FOCUS
            //    from win1 to win2 and queues KillFocus for win1.
            let mut win2 = crate::desktop::DesktopWindow::open(
                "FocusSecondary",
                64,
                48,
                DesktopPlacement::Normal,
                DesktopWindowOptions::default(),
            )
            .unwrap();
            assert!(
                !win1.has_focus(),
                "win1 must report unfocused immediately once SDL transfers SDL_WINDOW_INPUT_FOCUS"
            );
            assert!(win2.has_focus());
            assert_eq!(win1.pump_events(), [DesktopEvent::KillFocus]);
            assert!(!win1.has_focus());
            assert!(win2.pump_events().is_empty());
            assert!(win2.has_focus());

            // Event for another window must not alter win2's focus.
            let mut ev = SdlEvent::zeroed();
            ev.window = SdlWindowEvent {
                r#type: SDL_EVENT_WINDOW_FOCUS_LOST,
                reserved: 0,
                timestamp: ts,
                window_id: wid1,
                data1: 0,
                data2: 0,
            };
            push_event(api, ev);
            assert!(win2.pump_events().is_empty());
            assert!(win2.has_focus());
            assert_eq!(win1.pump_events(), [DesktopEvent::KillFocus]);
            assert!(!win1.has_focus());

            drop(win2);
            drop(win1);
        });
    }

    #[test]
    fn pen_rotation_and_monotonic_linux_clock_timestamps() {
        on_dummy_sdl_thread(|rt| {
            let api = rt.api().unwrap();
            let mut win = open_dummy_window(rt, DesktopPlacement::Normal);
            win.enable_direct_pen();
            let wid = win.window_id();

            // SAFETY: `SDL_GetTicksNS` has no pointer preconditions.
            let ts1 = unsafe { (api.get_ticks_ns)() };
            std::thread::sleep(std::time::Duration::from_millis(2));
            // SAFETY: `SDL_GetTicksNS` has no pointer preconditions.
            let ts2 = unsafe { (api.get_ticks_ns)() };
            assert!(ts2 > ts1);

            let push_axis = |timestamp: u64, pen_state: u32, axis: u32, value: f32| {
                let mut ev = SdlEvent::zeroed();
                ev.paxis = SdlPenAxisEvent {
                    r#type: SDL_EVENT_PEN_AXIS,
                    reserved: 0,
                    timestamp,
                    window_id: wid,
                    which: 17,
                    pen_state,
                    x: 12.0,
                    y: 34.0,
                    axis,
                    value,
                    device_type: 0,
                };
                push_event(api, ev);
            };

            let mut ev = SdlEvent::zeroed();
            ev.pproximity = SdlPenProximityEvent {
                r#type: SDL_EVENT_PEN_PROXIMITY_IN,
                reserved: 0,
                timestamp: ts1,
                window_id: wid,
                which: 17,
                pen_state: 0,
                device_type: 0,
            };
            push_event(api, ev);

            // Set initial pressure/tilt/rotation (-90 deg -> 270 deg) before PenDown.
            push_axis(ts1, 0, SDL_PEN_AXIS_PRESSURE, 0.5);
            push_axis(ts1, 0, SDL_PEN_AXIS_XTILT, -30.0);
            push_axis(ts1, 0, SDL_PEN_AXIS_YTILT, 45.0);
            push_axis(ts1, 0, SDL_PEN_AXIS_ROTATION, -90.0);

            let mut ev = SdlEvent::zeroed();
            ev.ptouch = SdlPenTouchEvent {
                r#type: SDL_EVENT_PEN_DOWN,
                reserved: 0,
                timestamp: ts1,
                window_id: wid,
                which: 17,
                pen_state: SDL_PEN_INPUT_DOWN,
                x: 12.0,
                y: 34.0,
                eraser: false,
                down: true,
                device_type: 0,
            };
            push_event(api, ev);

            // Valid monotonic later timestamp with wrapped rotation (-0.1 -> 0).
            push_axis(ts2, SDL_PEN_INPUT_DOWN, SDL_PEN_AXIS_ROTATION, -0.1);
            // Non-finite rotation must be ignored (keeps previous rotation 0).
            push_axis(ts2, SDL_PEN_INPUT_DOWN, SDL_PEN_AXIS_ROTATION, f32::NAN);
            push_axis(
                ts2,
                SDL_PEN_INPUT_DOWN,
                SDL_PEN_AXIS_ROTATION,
                f32::INFINITY,
            );
            // Pre-window timestamp (1 ns < sdl_origin_ns) -> DispatchMonotonic fallback, rotation -1.0 -> 359.
            push_axis(1, SDL_PEN_INPUT_DOWN, SDL_PEN_AXIS_ROTATION, -1.0);
            // Regressed timestamp (ts1 after dispatch fallback) -> DispatchMonotonic, never decreases.
            push_axis(ts1, SDL_PEN_INPUT_DOWN, SDL_PEN_AXIS_ROTATION, 180.0);
            // Future / out-of-bounds timestamp -> DispatchMonotonic, rotation 359.6 -> 0.
            push_axis(u64::MAX, SDL_PEN_INPUT_DOWN, SDL_PEN_AXIS_ROTATION, 359.6);
            // Another pre-window timestamp with -180.0 -> 180.
            push_axis(2, SDL_PEN_INPUT_DOWN, SDL_PEN_AXIS_ROTATION, -180.0);

            let samples: Vec<PenSample> = win
                .pump_events()
                .into_iter()
                .map(|e| match e {
                    DesktopEvent::Pen(s) => s,
                    other => panic!("expected Pen sample, got {other:?}"),
                })
                .collect();
            assert_eq!(samples.len(), 8, "unexpected pen samples: {samples:?}");
            for s in &samples {
                assert!(s.valid(), "invalid sample: {s:?}");
            }

            // Monotonically non-decreasing timestamps across all samples.
            for pair in samples.windows(2) {
                assert!(
                    pair[1].t0_us >= pair[0].t0_us,
                    "pen timestamp regressed: {} < {}",
                    pair[1].t0_us,
                    pair[0].t0_us
                );
            }
            assert!(
                samples[1].t0_us > samples[0].t0_us,
                "later monotonic SDL timestamp should advance: {} vs {}",
                samples[0].t0_us,
                samples[1].t0_us
            );

            assert_eq!(
                (
                    samples[0].phase,
                    samples[0].pressure,
                    samples[0].tilt_x,
                    samples[0].tilt_y,
                    samples[0].rotation,
                    samples[0].source,
                ),
                (
                    PenPhase::Down,
                    0.5,
                    -30,
                    45,
                    270,
                    PenTimeSource::LinuxMonotonic
                )
            );
            assert_eq!(
                (samples[1].rotation, samples[1].source),
                (0, PenTimeSource::LinuxMonotonic)
            );
            // NaN and INFINITY preserved previous rotation (0).
            assert_eq!(
                (samples[2].rotation, samples[2].source),
                (0, PenTimeSource::LinuxMonotonic)
            );
            assert_eq!(
                (samples[3].rotation, samples[3].source),
                (0, PenTimeSource::LinuxMonotonic)
            );
            // Dispatch fallback cases: pre-origin, regressed, future, pre-origin.
            assert_eq!(
                (samples[4].rotation, samples[4].source),
                (359, PenTimeSource::DispatchMonotonic)
            );
            assert_eq!(
                (samples[5].rotation, samples[5].source),
                (180, PenTimeSource::DispatchMonotonic)
            );
            assert_eq!(
                (samples[6].rotation, samples[6].source),
                (0, PenTimeSource::DispatchMonotonic)
            );
            assert_eq!(
                (samples[7].rotation, samples[7].source),
                (180, PenTimeSource::DispatchMonotonic)
            );

            // Missing timestamp (0 ns; note SDL_PushEvent auto-stamps 0 with SDL_GetTicksNS)
            // falls back to DispatchMonotonic without regressing.
            let (zero_us, zero_source) = win.pen_timestamp_us(0);
            assert_eq!(zero_source, PenTimeSource::DispatchMonotonic);
            assert!(zero_us >= samples[7].t0_us);
        });
    }

    /// SDL makes these gamepads up. Their numbers are what real ones of these makers have.
    #[test]
    fn a_window_hears_which_gamepads_come_and_go() {
        on_dummy_sdl_thread(|rt| {
            let api = rt.api().unwrap();
            let mut win = open_dummy_window(rt, DesktopPlacement::Normal);
            let attach = |vendor, product| {
                let desc = SdlVirtualJoystickDesc::gamepad(c"Made up", vendor, product);
                // SAFETY: `desc` is complete, and this is SDL's owning thread.
                let which = unsafe { (api.attach_virtual_joystick)(&desc) };
                assert_ne!(which, 0, "{}", api.last_error());
                which
            };
            // SAFETY: This is SDL's owning thread.
            let detach = |which| assert!(unsafe { (api.detach_virtual_joystick)(which) });
            let connected = |events: &[DesktopEvent], which| {
                let kinds = events.iter().filter_map(|event| match *event {
                    DesktopEvent::GamepadConnected { gamepad, kind } if gamepad == which => {
                        Some(kind)
                    }
                    _ => None,
                });
                let kinds: Vec<_> = kinds.collect();
                assert!(!kinds.is_empty(), "nothing of {which} in {events:?}");
                assert!(kinds.iter().all(|kind| *kind == kinds[0]), "{kinds:?}");
                kinds[0]
            };
            let mut known = Vec::new();
            for (vendor, product, model) in [
                (0x045e, 0x028e, GamepadModel::Xbox360),
                (0x045e, 0x0b12, GamepadModel::Xbox),
                (0x054c, 0x0268, GamepadModel::PlayStation3),
                (0x054c, 0x09cc, GamepadModel::PlayStation4),
                (0x054c, 0x0ce6, GamepadModel::PlayStation5),
                (0x057e, 0x2009, GamepadModel::Switch),
                (0x057e, 0x2006, GamepadModel::JoyCon),
                (0x057e, 0x2007, GamepadModel::JoyCon),
                (0x1209, 0x0001, GamepadModel::Other),
            ] {
                let which = attach(vendor, product);
                let kind = connected(&win.pump_events(), which);
                assert_eq!(kind, model.into(), "{vendor:04x}:{product:04x}");
                known.push((which, kind));
            }

            // A window that opens later hears of all that are there.
            let mut later = open_window(rt, DesktopPlacement::Minimised);
            let events = later.pump_events();
            for (which, kind) in &known {
                assert_eq!(connected(&events, *which), *kind);
            }
            drop(later);

            // Its buttons come with the same number, and then it goes.
            let (switch, _) = known[5];
            let gamepad = GAMEPADS.with_borrow(|gamepads| gamepads[&switch]);
            // SAFETY: The gamepad is open, so it has a joystick, which SDL made up.
            unsafe {
                let joystick = (api.get_gamepad_joystick)(gamepad.as_ptr());
                let south = c_int::from(SDL_GAMEPAD_BUTTON_SOUTH);
                assert!((api.set_joystick_virtual_button)(joystick, south, true));
            }
            // SDL reads made-up gamepads once per round.
            let pressed: Vec<_> = (0..2).flat_map(|_| win.pump_events()).collect();
            let of_switch = pressed.iter().any(|event| {
                matches!(event, DesktopEvent::GamepadButton { gamepad, button: GamepadButton::South, down: true, .. } if *gamepad == switch)
            });
            assert!(of_switch, "{pressed:?}");
            for (which, _) in known {
                detach(which);
                let removed = DesktopEvent::GamepadRemoved { gamepad: which };
                let events = win.pump_events();
                assert_eq!(events.iter().filter(|e| **e == removed).count(), 1);
            }
        });
    }

    #[test]
    fn letters_that_sdl_guesses_are_not_taken_for_known() {
        let xbox = [1, 2, 3, 4];
        assert_eq!(gamepad_kind(1, xbox), GamepadModel::Other.into());
        assert_eq!(gamepad_kind(99, [0; 4]), GamepadModel::Other.into());
        assert_eq!(
            gamepad_kind(SDL_GAMEPAD_TYPE_XBOXONE, xbox),
            GamepadKind::default()
        );
        assert_eq!(
            gamepad_kind(SDL_GAMEPAD_TYPE_STEAM, xbox),
            GamepadModel::Steam.into()
        );
        let cube = gamepad_kind(SDL_GAMEPAD_TYPE_GAMECUBE, [1, 3, 2, 4]);
        assert_eq!(cube, GamepadModel::GameCube.into());
        // A mapping can say what is on the buttons of a gamepad without a name.
        let crosses = gamepad_kind(1, [5, 6, 7, 8]);
        assert_eq!(crosses.model, GamepadModel::Other);
        assert_eq!(crosses.button(GamepadButton::East), "Circle");
    }

    #[test]
    fn gamepad_events_translate_axes_buttons_and_hotplug_on_dummy_driver() {
        on_dummy_sdl_thread(|rt| {
            let api = rt.api().unwrap();
            let mut win = open_dummy_window(rt, DesktopPlacement::Normal);
            // Open and drop a sibling window to verify ref-counted gamepad teardown stays clean.
            let sibling = open_dummy_window(rt, DesktopPlacement::Minimised);
            drop(sibling);

            // SAFETY: `SDL_GetTicksNS` has no pointer preconditions.
            let ts = unsafe { (api.get_ticks_ns)() };

            // Synthetic hotplug events for an absent joystick ID must not crash or emit DesktopEvents.
            for r#type in [SDL_EVENT_GAMEPAD_ADDED, SDL_EVENT_GAMEPAD_REMOVED] {
                let mut ev = SdlEvent::zeroed();
                ev.gdevice = SdlGamepadDeviceEvent {
                    r#type,
                    reserved: 0,
                    timestamp: ts,
                    which: 99_999,
                };
                push_event(api, ev);
            }

            // Axis events (including i16::MIN, 0, i16::MAX, negative trigger clamp, and unknown axis).
            for &(axis, value) in &[
                (SDL_GAMEPAD_AXIS_LEFTX, i16::MIN),
                (SDL_GAMEPAD_AXIS_LEFTY, 0),
                (SDL_GAMEPAD_AXIS_RIGHTX, i16::MAX),
                (SDL_GAMEPAD_AXIS_LEFT_TRIGGER, -500),
                (SDL_GAMEPAD_AXIS_RIGHT_TRIGGER, i16::MAX),
                (99, 1234),
            ] {
                let mut ev = SdlEvent::zeroed();
                ev.gaxis = SdlGamepadAxisEvent {
                    r#type: SDL_EVENT_GAMEPAD_AXIS_MOTION,
                    reserved: 0,
                    timestamp: ts,
                    which: 5,
                    axis,
                    padding1: 0,
                    padding2: 0,
                    padding3: 0,
                    value,
                    padding4: 0,
                };
                push_event(api, ev);
            }

            // Button events (down/up + unknown button ignored).
            for &(r#type, button, down) in &[
                (
                    SDL_EVENT_GAMEPAD_BUTTON_DOWN,
                    SDL_GAMEPAD_BUTTON_SOUTH,
                    true,
                ),
                (SDL_EVENT_GAMEPAD_BUTTON_UP, SDL_GAMEPAD_BUTTON_SOUTH, false),
                (
                    SDL_EVENT_GAMEPAD_BUTTON_DOWN,
                    SDL_GAMEPAD_BUTTON_DPAD_UP,
                    true,
                ),
                (
                    SDL_EVENT_GAMEPAD_BUTTON_DOWN,
                    SDL_GAMEPAD_BUTTON_START,
                    true,
                ),
                (SDL_EVENT_GAMEPAD_BUTTON_DOWN, 255, true),
            ] {
                let mut ev = SdlEvent::zeroed();
                ev.gbutton = SdlGamepadButtonEvent {
                    r#type,
                    reserved: 0,
                    timestamp: ts,
                    which: 5,
                    button,
                    down,
                    padding1: 0,
                    padding2: 0,
                };
                push_event(api, ev);
            }

            let events = win.pump_events();
            assert_eq!(events.len(), 9, "unexpected gamepad events: {events:?}");

            assert!(matches!(
                events[0],
                DesktopEvent::GamepadAxis {
                    gamepad: 5,
                    axis: GamepadAxis::LeftX,
                    value: i16::MIN,
                    normalized,
                    ..
                } if normalized == -1.0
            ));
            assert!(matches!(
                events[1],
                DesktopEvent::GamepadAxis {
                    gamepad: 5,
                    axis: GamepadAxis::LeftY,
                    value: 0,
                    normalized,
                    ..
                } if normalized == 0.0
            ));
            assert!(matches!(
                events[2],
                DesktopEvent::GamepadAxis {
                    gamepad: 5,
                    axis: GamepadAxis::RightX,
                    value: i16::MAX,
                    normalized,
                    ..
                } if normalized == 1.0
            ));
            assert!(matches!(
                events[3],
                DesktopEvent::GamepadAxis {
                    gamepad: 5,
                    axis: GamepadAxis::LeftTrigger,
                    value: -500,
                    normalized,
                    ..
                } if normalized == 0.0
            ));
            assert!(matches!(
                events[4],
                DesktopEvent::GamepadAxis {
                    gamepad: 5,
                    axis: GamepadAxis::RightTrigger,
                    value: i16::MAX,
                    normalized,
                    ..
                } if normalized == 1.0
            ));
            assert!(matches!(
                events[5],
                DesktopEvent::GamepadButton {
                    gamepad: 5,
                    button: GamepadButton::South,
                    down: true,
                    ..
                }
            ));
            assert!(matches!(
                events[6],
                DesktopEvent::GamepadButton {
                    gamepad: 5,
                    button: GamepadButton::South,
                    down: false,
                    ..
                }
            ));
            assert!(matches!(
                events[7],
                DesktopEvent::GamepadButton {
                    gamepad: 5,
                    button: GamepadButton::DPadUp,
                    down: true,
                    ..
                }
            ));
            assert!(matches!(
                events[8],
                DesktopEvent::GamepadButton {
                    gamepad: 5,
                    button: GamepadButton::Start,
                    down: true,
                    ..
                }
            ));
        });
    }
}

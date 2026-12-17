//! Cross-platform multi-window host (`WindowHost`) with isolated per-window `InputEvent` queues.
//!
//! On Windows this re-exports the Win32 `WindowHost` from [`crate::win32`].
//! On Linux this provides an SDL3-backed `WindowHost` sharing the process-wide
//! `SdlVideoRuntime` with [`crate::desktop::DesktopWindow`].

pub use crate::win32::WindowError;

#[cfg(not(target_os = "linux"))]
pub use crate::win32::WindowHost;

#[cfg(target_os = "linux")]
mod imp {
    use crate::events::{EventKind, InputEvent, MouseButton, WindowId};
    use crate::latency::{Clock, QpcClock};
    use crate::linux::keymap::sdl_key_to_vk;
    use crate::linux::sdl3::{
        SDL_BUTTON_LEFT, SDL_BUTTON_MIDDLE, SDL_BUTTON_RIGHT, SDL_EVENT_KEY_DOWN, SDL_EVENT_KEY_UP,
        SDL_EVENT_LAST, SDL_EVENT_MOUSE_BUTTON_DOWN, SDL_EVENT_MOUSE_BUTTON_UP,
        SDL_EVENT_MOUSE_MOTION, SDL_EVENT_QUIT, SDL_EVENT_USER, SDL_EVENT_WINDOW_CLOSE_REQUESTED,
        SDL_EVENT_WINDOW_DESTROYED, SDL_EVENT_WINDOW_RESIZED, SDL_WINDOW_HIDDEN, Sdl3Api, SdlEvent,
        SdlKeyboardEvent, SdlMouseMotionEvent, SdlUserEvent, SdlWindow, SdlWindowEvent,
        acquire_video_runtime_with_hint,
    };
    use crate::win32::WindowError;
    use core::ffi::c_int;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::marker::PhantomData;
    use std::ptr::NonNull;
    use std::sync::OnceLock;

    static LATENCY_PROBE_EVENT: OnceLock<u32> = OnceLock::new();

    fn register_probe_event(api: &Sdl3Api) -> Result<u32, WindowError> {
        if let Some(&event_type) = LATENCY_PROBE_EVENT.get() {
            return Ok(event_type);
        }
        // SAFETY: `SDL_RegisterEvents` is thread-safe and accepts a positive event count.
        let event_type = unsafe { (api.register_events)(1) };
        if event_type == 0 || !(SDL_EVENT_USER..=SDL_EVENT_LAST).contains(&event_type) {
            return Err(WindowError::OsError(format!(
                "SDL_RegisterEvents(1) failed (returned {event_type}): {}",
                api.last_error()
            )));
        }
        Ok(*LATENCY_PROBE_EVENT.get_or_init(|| event_type))
    }

    fn fallback_video_driver_hint() -> Option<CString> {
        if std::env::var_os("SDL_VIDEO_DRIVER").is_some_and(|v| !v.is_empty()) {
            return None;
        }
        let legacy = std::env::var("SDL_VIDEODRIVER").ok()?;
        if legacy.is_empty() {
            return None;
        }
        CString::new(legacy).ok()
    }

    struct WindowSlot {
        id: WindowId,
        window: NonNull<SdlWindow>,
        events: Vec<InputEvent>,
        alive: bool,
    }

    /// Multi-window SDL3 host on Linux with strictly isolated per-window `InputEvent` queues.
    ///
    /// Shares the single-threaded process-wide SDL3 video runtime with
    /// [`crate::desktop::DesktopWindow`] (`!Send`, `!Sync`) and destroys only the windows it
    /// created on [`Drop`].
    pub struct WindowHost {
        api: &'static Sdl3Api,
        probe_event_type: u32,
        clock: QpcClock,
        next_id: u64,
        id_to_sdl: HashMap<WindowId, u32>,
        slots: RefCell<HashMap<u32, WindowSlot>>,
        _not_send: PhantomData<*const ()>,
    }

    impl WindowHost {
        pub fn new() -> Result<Self, WindowError> {
            let driver_hint = fallback_video_driver_hint();
            let rt = acquire_video_runtime_with_hint(driver_hint.as_deref())
                .map_err(WindowError::OsError)?;
            let api = rt.api().map_err(WindowError::OsError)?;
            let probe_event_type = register_probe_event(api)?;
            Ok(Self {
                api,
                probe_event_type,
                clock: QpcClock::new(),
                next_id: 1,
                id_to_sdl: HashMap::new(),
                slots: RefCell::new(HashMap::new()),
                _not_send: PhantomData,
            })
        }

        pub fn clock(&self) -> &QpcClock {
            &self.clock
        }

        pub fn create_window(
            &mut self,
            title: &str,
            width: i32,
            height: i32,
        ) -> Result<WindowId, WindowError> {
            if width <= 0 || height <= 0 {
                return Err(WindowError::OsError(format!(
                    "invalid window size {width}x{height}"
                )));
            }
            let c_title = CString::new(title)
                .map_err(|_| WindowError::OsError("window title contains interior NUL".into()))?;

            // SAFETY: `c_title` is NUL-terminated and we are on the SDL video owning thread.
            let raw_window = unsafe {
                (self.api.create_window)(
                    c_title.as_ptr(),
                    width as c_int,
                    height as c_int,
                    SDL_WINDOW_HIDDEN,
                )
            };
            let window = NonNull::new(raw_window).ok_or_else(|| {
                WindowError::OsError(format!(
                    "SDL_CreateWindow failed: {}",
                    self.api.last_error()
                ))
            })?;

            // SAFETY: `window` is a valid live `SDL_Window` owned by this thread.
            let sdl_id = unsafe { (self.api.get_window_id)(window.as_ptr()) };
            if sdl_id == 0 {
                // SAFETY: Clean up the window we just created before returning an error.
                unsafe {
                    (self.api.destroy_window)(window.as_ptr());
                }
                return Err(WindowError::OsError(format!(
                    "SDL_GetWindowID failed: {}",
                    self.api.last_error()
                )));
            }

            let id = WindowId(self.next_id);
            self.next_id += 1;

            self.slots.borrow_mut().insert(
                sdl_id,
                WindowSlot {
                    id,
                    window,
                    events: Vec::new(),
                    alive: true,
                },
            );
            self.id_to_sdl.insert(id, sdl_id);

            self.pump_messages();
            // Drop initial creation-time window events so callers see posted input cleanly.
            self.take_events(id)?;
            Ok(id)
        }

        fn sdl_id_for(&self, id: WindowId) -> Result<u32, WindowError> {
            self.id_to_sdl
                .get(&id)
                .copied()
                .ok_or(WindowError::UnknownWindow(id))
        }

        fn push_sdl_event(&self, mut ev: SdlEvent, op: &str) -> Result<(), WindowError> {
            // SAFETY: `ev` is a fully initialized `SdlEvent` pushed on the SDL owning thread.
            let ok = unsafe { (self.api.push_event)(&mut ev) };
            if !ok {
                return Err(WindowError::OsError(format!(
                    "{op} failed: {}",
                    self.api.last_error()
                )));
            }
            Ok(())
        }

        /// Returns the non-zero `SDL_Window*` pointer encoded as `isize` for this window.
        pub fn native_handle(&self, id: WindowId) -> Result<isize, WindowError> {
            let sdl_id = self.sdl_id_for(id)?;
            let slots = self.slots.borrow();
            let slot = slots.get(&sdl_id).ok_or(WindowError::UnknownWindow(id))?;
            Ok(slot.window.as_ptr().addr() as isize)
        }

        pub fn is_alive(&self, id: WindowId) -> Result<bool, WindowError> {
            let sdl_id = self.sdl_id_for(id)?;
            let slots = self.slots.borrow();
            let slot = slots.get(&sdl_id).ok_or(WindowError::UnknownWindow(id))?;
            // SAFETY: `SDL_GetWindowFromID` safely returns null if `sdl_id` is no longer live.
            let os_alive = unsafe { (self.api.get_window_from_id)(sdl_id) } == slot.window.as_ptr();
            Ok(os_alive && slot.alive)
        }

        pub fn post_key(&self, id: WindowId, code: u32, down: bool) -> Result<(), WindowError> {
            let sdl_id = self.sdl_id_for(id)?;
            let mut ev = SdlEvent::zeroed();
            ev.key = SdlKeyboardEvent {
                r#type: if down {
                    SDL_EVENT_KEY_DOWN
                } else {
                    SDL_EVENT_KEY_UP
                },
                reserved: 0,
                timestamp: 0,
                window_id: sdl_id,
                which: 0,
                scancode: 0,
                key: code,
                r#mod: 0,
                raw: 0,
                down,
                repeat: false,
            };
            self.push_sdl_event(ev, "SDL_PushEvent key")
        }

        pub fn post_mouse_move(&self, id: WindowId, x: i32, y: i32) -> Result<(), WindowError> {
            let sdl_id = self.sdl_id_for(id)?;
            let mut ev = SdlEvent::zeroed();
            ev.motion = SdlMouseMotionEvent {
                r#type: SDL_EVENT_MOUSE_MOTION,
                reserved: 0,
                timestamp: 0,
                window_id: sdl_id,
                which: 0,
                state: 0,
                x: x as f32,
                y: y as f32,
                xrel: 0.0,
                yrel: 0.0,
            };
            self.push_sdl_event(ev, "SDL_PushEvent mouse move")
        }

        pub fn post_latency_probe(&self, id: WindowId, x: i32, y: i32) -> Result<u64, WindowError> {
            let sdl_id = self.sdl_id_for(id)?;
            let t0_us = self.clock.now_us();
            let mut ev = SdlEvent::zeroed();
            ev.user = SdlUserEvent {
                r#type: self.probe_event_type,
                reserved: 0,
                timestamp: 0,
                window_id: sdl_id,
                code: x,
                data1: core::ptr::without_provenance_mut(t0_us as usize),
                data2: core::ptr::without_provenance_mut(y as isize as usize),
            };
            self.push_sdl_event(ev, "SDL_PushEvent latency probe")?;
            Ok(t0_us)
        }

        pub fn post_close(&self, id: WindowId) -> Result<(), WindowError> {
            let sdl_id = self.sdl_id_for(id)?;
            let mut ev = SdlEvent::zeroed();
            ev.window = SdlWindowEvent {
                r#type: SDL_EVENT_WINDOW_CLOSE_REQUESTED,
                reserved: 0,
                timestamp: 0,
                window_id: sdl_id,
                data1: 0,
                data2: 0,
            };
            self.push_sdl_event(ev, "SDL_PushEvent close")
        }

        pub fn pump_messages(&self) {
            let mut ev = SdlEvent::zeroed();
            let mut slots = self.slots.borrow_mut();
            // SAFETY: `ev` is writable and we are on the SDL video owning thread.
            while unsafe { (self.api.poll_event)(&mut ev) } {
                let t1_us = self.clock.now_us();
                // SAFETY: `r#type` is the leading discriminant shared by all `SdlEvent` variants.
                let ev_type = unsafe { ev.r#type };

                if ev_type == self.probe_event_type {
                    // SAFETY: `ev_type` matches our registered `SdlUserEvent`.
                    let user = unsafe { ev.user };
                    if let Some(slot) = slots.get_mut(&user.window_id) {
                        let t0_us = user.data1.addr() as u64;
                        let x = user.code;
                        let y = user.data2.addr() as isize as i32;
                        slot.events.push(InputEvent {
                            window: slot.id,
                            t0_us,
                            t1_us,
                            kind: EventKind::MouseMove { x, y },
                        });
                    }
                    continue;
                }

                // SAFETY: Each union field read below matches the `ev_type` tag returned by SDL3.
                unsafe {
                    match ev_type {
                        SDL_EVENT_KEY_DOWN | SDL_EVENT_KEY_UP => {
                            let key = ev.key;
                            if let Some(slot) = slots.get_mut(&key.window_id) {
                                let code = if key.scancode == 0 {
                                    key.key
                                } else {
                                    sdl_key_to_vk(key.scancode, key.key)
                                        .map(|vk| vk as u32)
                                        .unwrap_or(key.key)
                                };
                                slot.events.push(InputEvent {
                                    window: slot.id,
                                    t0_us: t1_us,
                                    t1_us,
                                    kind: EventKind::Key {
                                        code,
                                        down: ev_type == SDL_EVENT_KEY_DOWN,
                                    },
                                });
                            }
                        }
                        SDL_EVENT_MOUSE_MOTION => {
                            let motion = ev.motion;
                            if let Some(slot) = slots.get_mut(&motion.window_id) {
                                slot.events.push(InputEvent {
                                    window: slot.id,
                                    t0_us: t1_us,
                                    t1_us,
                                    kind: EventKind::MouseMove {
                                        x: motion.x.round() as i32,
                                        y: motion.y.round() as i32,
                                    },
                                });
                            }
                        }
                        SDL_EVENT_MOUSE_BUTTON_DOWN | SDL_EVENT_MOUSE_BUTTON_UP => {
                            let btn = ev.button;
                            let button = match btn.button {
                                SDL_BUTTON_LEFT => Some(MouseButton::Left),
                                SDL_BUTTON_RIGHT => Some(MouseButton::Right),
                                SDL_BUTTON_MIDDLE => Some(MouseButton::Middle),
                                _ => None,
                            };
                            if let (Some(button), Some(slot)) =
                                (button, slots.get_mut(&btn.window_id))
                            {
                                slot.events.push(InputEvent {
                                    window: slot.id,
                                    t0_us: t1_us,
                                    t1_us,
                                    kind: EventKind::MouseButton {
                                        button,
                                        down: ev_type == SDL_EVENT_MOUSE_BUTTON_DOWN,
                                        x: btn.x.round() as i32,
                                        y: btn.y.round() as i32,
                                    },
                                });
                            }
                        }
                        SDL_EVENT_WINDOW_RESIZED => {
                            let win = ev.window;
                            if let Some(slot) = slots.get_mut(&win.window_id) {
                                slot.events.push(InputEvent {
                                    window: slot.id,
                                    t0_us: t1_us,
                                    t1_us,
                                    kind: EventKind::Resize {
                                        width: win.data1.max(0) as u32,
                                        height: win.data2.max(0) as u32,
                                    },
                                });
                            }
                        }
                        SDL_EVENT_WINDOW_CLOSE_REQUESTED => {
                            let win = ev.window;
                            if let Some(slot) = slots.get_mut(&win.window_id) {
                                slot.events.push(InputEvent {
                                    window: slot.id,
                                    t0_us: t1_us,
                                    t1_us,
                                    kind: EventKind::Close,
                                });
                            }
                        }
                        SDL_EVENT_WINDOW_DESTROYED => {
                            let win = ev.window;
                            if let Some(slot) = slots.get_mut(&win.window_id) {
                                slot.alive = false;
                            }
                        }
                        SDL_EVENT_QUIT => {
                            for slot in slots.values_mut() {
                                if slot.alive {
                                    slot.events.push(InputEvent {
                                        window: slot.id,
                                        t0_us: t1_us,
                                        t1_us,
                                        kind: EventKind::Close,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        pub fn take_events(&self, id: WindowId) -> Result<Vec<InputEvent>, WindowError> {
            let sdl_id = self.sdl_id_for(id)?;
            let mut slots = self.slots.borrow_mut();
            let entry = slots
                .get_mut(&sdl_id)
                .ok_or(WindowError::UnknownWindow(id))?;
            Ok(core::mem::take(&mut entry.events))
        }
    }

    impl Drop for WindowHost {
        fn drop(&mut self) {
            self.id_to_sdl.clear();
            let slots = self.slots.get_mut();
            for (_, slot) in slots.drain() {
                // SAFETY: Each `slot.window` was created by `SDL_CreateWindow` on this thread
                // and is destroyed exactly once here without shutting down the shared video runtime.
                unsafe {
                    (self.api.destroy_window)(slot.window.as_ptr());
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use imp::WindowHost;

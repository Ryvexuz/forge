//! Multi-window Win32 host (`WindowHost`), isolated per-window `InputEvent` queues.

#[cfg(not(target_os = "linux"))]
use crate::events::InputEvent;
use crate::events::WindowId;
#[cfg(windows)]
use crate::events::{EventKind, MouseButton};
#[cfg(windows)]
use crate::latency::Clock;
#[cfg(not(target_os = "linux"))]
use crate::latency::QpcClock;
use core::fmt;
#[cfg(windows)]
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowError {
    Unsupported,
    UnknownWindow(WindowId),
    OsError(String),
}

impl fmt::Display for WindowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(f, "Win32 windowing is unsupported on this platform"),
            Self::UnknownWindow(id) => write!(f, "unknown window id {}", id.0),
            Self::OsError(msg) => write!(f, "Win32 error: {msg}"),
        }
    }
}

impl std::error::Error for WindowError {}

#[cfg(windows)]
mod imp {
    use super::*;
    use core::ffi::c_void;
    use std::cell::RefCell;

    type Hwnd = isize;
    type Hinstance = isize;
    type Wparam = usize;
    type Lparam = isize;
    type Lresult = isize;

    const CS_OWNDC: u32 = 0x0020;
    const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
    const CW_USEDEFAULT: i32 = -2147483648;
    const PM_REMOVE: u32 = 0x0001;
    const GWLP_USERDATA: i32 = -21;

    const WM_DESTROY: u32 = 0x0002;
    const WM_SIZE: u32 = 0x0005;
    const WM_CLOSE: u32 = 0x0010;
    const WM_KEYDOWN: u32 = 0x0100;
    const WM_KEYUP: u32 = 0x0101;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_RBUTTONDOWN: u32 = 0x0204;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_MBUTTONDOWN: u32 = 0x0207;
    const WM_MBUTTONUP: u32 = 0x0208;
    /// Custom message carrying `t0_us` (lower 32 bits in wParam or full via shared slot) for latency probes.
    const WM_APP_LATENCY_PROBE: u32 = 0x8001;

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: extern "system" fn(Hwnd, u32, Wparam, Lparam) -> Lresult,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: Hinstance,
        h_icon: isize,
        h_cursor: isize,
        hbr_background: isize,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: isize,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        w_param: Wparam,
        l_param: Lparam,
        time: u32,
        pt: Point,
    }

    const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x0000_1000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lpModuleName: *const u16) -> Hinstance;
        fn GetLastError() -> u32;
        fn SetDefaultDllDirectories(directoryFlags: u32) -> i32;
    }

    fn harden_process_dll_search() {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            // SAFETY: Restricts default Win32 DLL search paths away from CWD once at startup.
            unsafe {
                let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
            }
        });
    }

    #[allow(clashing_extern_declarations)]
    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            dwExStyle: u32,
            lpClassName: *const u16,
            lpWindowName: *const u16,
            dwStyle: u32,
            x: i32,
            y: i32,
            nWidth: i32,
            nHeight: i32,
            hWndParent: Hwnd,
            hMenu: isize,
            hInstance: Hinstance,
            lpParam: *const c_void,
        ) -> Hwnd;
        fn DestroyWindow(hWnd: Hwnd) -> i32;
        fn IsWindow(hWnd: Hwnd) -> i32;
        fn DefWindowProcW(hWnd: Hwnd, msg: u32, wParam: Wparam, lParam: Lparam) -> Lresult;
        fn PeekMessageW(
            lpMsg: *mut Msg,
            hWnd: Hwnd,
            wMsgFilterMin: u32,
            wMsgFilterMax: u32,
            wRemoveMsg: u32,
        ) -> i32;
        fn TranslateMessage(lpMsg: *const Msg) -> i32;
        fn DispatchMessageW(lpMsg: *const Msg) -> Lresult;
        fn PostMessageW(hWnd: Hwnd, msg: u32, wParam: Wparam, lParam: Lparam) -> i32;
        fn SetWindowLongPtrW(hWnd: Hwnd, nIndex: i32, dwNewLong: isize) -> isize;
        fn GetWindowLongPtrW(hWnd: Hwnd, nIndex: i32) -> isize;
    }

    struct WindowSlot {
        id: WindowId,
        events: Vec<InputEvent>,
        alive: bool,
    }

    struct SharedQueue {
        clock: QpcClock,
        queues: RefCell<HashMap<Hwnd, WindowSlot>>,
    }

    thread_local! {
        static CLASS_ATOM: std::cell::Cell<u16> = const { std::cell::Cell::new(0) };
    }

    fn to_wide(s: &str) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(core::iter::once(0))
            .collect()
    }

    #[inline]
    fn signed_lo(lp: Lparam) -> i32 {
        (lp & 0xFFFF) as i16 as i32
    }

    #[inline]
    fn signed_hi(lp: Lparam) -> i32 {
        ((lp >> 16) & 0xFFFF) as i16 as i32
    }

    extern "system" fn wnd_proc(hwnd: Hwnd, msg: u32, w_param: Wparam, l_param: Lparam) -> Lresult {
        // SAFETY: Reading `GWLP_USERDATA` from the `hwnd` passed to `wnd_proc` is valid.
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const SharedQueue;
        if !ptr.is_null() {
            // SAFETY: `GWLP_USERDATA` points to `WindowHost::shared` and is cleared before `DestroyWindow` in `Drop`.
            let shared = unsafe { &*ptr };
            let t1_us = shared.clock.now_us();
            let mut map = shared.queues.borrow_mut();
            if let Some(slot) = map.get_mut(&hwnd) {
                let win = slot.id;
                let events = &mut slot.events;
                let alive = &mut slot.alive;
                match msg {
                    WM_APP_LATENCY_PROBE => {
                        let t0_us = w_param as u64;
                        let x = signed_lo(l_param);
                        let y = signed_hi(l_param);
                        events.push(InputEvent {
                            window: win,
                            t0_us,
                            t1_us,
                            kind: EventKind::MouseMove { x, y },
                        });
                        return 0;
                    }
                    WM_MOUSEMOVE => {
                        events.push(InputEvent {
                            window: win,
                            t0_us: t1_us,
                            t1_us,
                            kind: EventKind::MouseMove {
                                x: signed_lo(l_param),
                                y: signed_hi(l_param),
                            },
                        });
                        return 0;
                    }
                    WM_KEYDOWN | WM_KEYUP => {
                        events.push(InputEvent {
                            window: win,
                            t0_us: t1_us,
                            t1_us,
                            kind: EventKind::Key {
                                code: w_param as u32,
                                down: msg == WM_KEYDOWN,
                            },
                        });
                        return 0;
                    }
                    WM_LBUTTONDOWN | WM_LBUTTONUP => {
                        events.push(InputEvent {
                            window: win,
                            t0_us: t1_us,
                            t1_us,
                            kind: EventKind::MouseButton {
                                button: MouseButton::Left,
                                down: msg == WM_LBUTTONDOWN,
                                x: signed_lo(l_param),
                                y: signed_hi(l_param),
                            },
                        });
                        return 0;
                    }
                    WM_RBUTTONDOWN | WM_RBUTTONUP => {
                        events.push(InputEvent {
                            window: win,
                            t0_us: t1_us,
                            t1_us,
                            kind: EventKind::MouseButton {
                                button: MouseButton::Right,
                                down: msg == WM_RBUTTONDOWN,
                                x: signed_lo(l_param),
                                y: signed_hi(l_param),
                            },
                        });
                        return 0;
                    }
                    WM_MBUTTONDOWN | WM_MBUTTONUP => {
                        events.push(InputEvent {
                            window: win,
                            t0_us: t1_us,
                            t1_us,
                            kind: EventKind::MouseButton {
                                button: MouseButton::Middle,
                                down: msg == WM_MBUTTONDOWN,
                                x: signed_lo(l_param),
                                y: signed_hi(l_param),
                            },
                        });
                        return 0;
                    }
                    WM_SIZE => {
                        let width = (l_param & 0xFFFF) as u32;
                        let height = ((l_param >> 16) & 0xFFFF) as u32;
                        events.push(InputEvent {
                            window: win,
                            t0_us: t1_us,
                            t1_us,
                            kind: EventKind::Resize { width, height },
                        });
                        return 0;
                    }
                    WM_CLOSE => {
                        events.push(InputEvent {
                            window: win,
                            t0_us: t1_us,
                            t1_us,
                            kind: EventKind::Close,
                        });
                        return 0;
                    }
                    WM_DESTROY => {
                        *alive = false;
                        return 0;
                    }
                    _ => {}
                }
            }
        }
        // SAFETY: Forwards unhandled messages to `DefWindowProcW` with `wnd_proc`'s exact arguments.
        unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) }
    }

    pub struct WindowHost {
        next_id: u64,
        hinstance: Hinstance,
        class_name: Vec<u16>,
        id_to_hwnd: HashMap<WindowId, Hwnd>,
        shared: Box<SharedQueue>,
    }

    impl WindowHost {
        pub fn new() -> Result<Self, WindowError> {
            harden_process_dll_search();
            // SAFETY: Passing null returns the HINSTANCE of the current executable module.
            let hinstance = unsafe { GetModuleHandleW(core::ptr::null()) };
            let class_str = format!("BroadswordWindowClass_{}", std::process::id());
            let class_name = to_wide(&class_str);

            CLASS_ATOM.with(|atom| -> Result<(), WindowError> {
                if atom.get() == 0 {
                    let wc = WndClassExW {
                        cb_size: core::mem::size_of::<WndClassExW>() as u32,
                        style: CS_OWNDC,
                        lpfn_wnd_proc: wnd_proc,
                        cb_cls_extra: 0,
                        cb_wnd_extra: 0,
                        h_instance: hinstance,
                        h_icon: 0,
                        h_cursor: 0,
                        hbr_background: 0,
                        lpsz_menu_name: core::ptr::null(),
                        lpsz_class_name: class_name.as_ptr(),
                        h_icon_sm: 0,
                    };
                    // SAFETY: `wc` is fully initialized with valid `class_name` and `wnd_proc`.
                    let reg = unsafe { RegisterClassExW(&wc) };
                    if reg == 0 {
                        // SAFETY: `GetLastError` reads the calling thread's Win32 last-error code.
                        let err = unsafe { GetLastError() };
                        // ERROR_CLASS_ALREADY_EXISTS = 1410
                        if err != 1410 {
                            return Err(WindowError::OsError(format!(
                                "RegisterClassExW failed ({err})"
                            )));
                        }
                    }
                    atom.set(1);
                }
                Ok(())
            })?;

            Ok(Self {
                next_id: 1,
                hinstance,
                class_name,
                id_to_hwnd: HashMap::new(),
                shared: Box::new(SharedQueue {
                    clock: QpcClock::new(),
                    queues: RefCell::new(HashMap::new()),
                }),
            })
        }

        pub fn clock(&self) -> &QpcClock {
            &self.shared.clock
        }

        pub fn create_window(
            &mut self,
            title: &str,
            width: i32,
            height: i32,
        ) -> Result<WindowId, WindowError> {
            let title_w = to_wide(title);
            // SAFETY: `self.class_name` and `title_w` are NUL-terminated UTF-16 strings and `self.hinstance` is valid.
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    self.class_name.as_ptr(),
                    title_w.as_ptr(),
                    WS_OVERLAPPEDWINDOW,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    width,
                    height,
                    0,
                    0,
                    self.hinstance,
                    core::ptr::null(),
                )
            };
            if hwnd == 0 {
                // SAFETY: `GetLastError` reads the calling thread's Win32 last-error code.
                let err = unsafe { GetLastError() };
                return Err(WindowError::OsError(format!(
                    "CreateWindowExW failed ({err})"
                )));
            }
            let id = WindowId(self.next_id);
            self.next_id += 1;

            let shared_ptr: *const SharedQueue = &*self.shared;
            // SAFETY: `hwnd` is a newly created window and `self.shared` outlives it until cleared in `Drop`.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, shared_ptr as isize);
            }
            self.shared.queues.borrow_mut().insert(
                hwnd,
                WindowSlot {
                    id,
                    events: Vec::new(),
                    alive: true,
                },
            );
            self.id_to_hwnd.insert(id, hwnd);
            self.pump_messages();
            // Drop initial WM_SIZE emitted during creation so caller sees posted input cleanly.
            self.take_events(id)?;
            Ok(id)
        }

        pub fn native_handle(&self, id: WindowId) -> Result<isize, WindowError> {
            self.id_to_hwnd
                .get(&id)
                .copied()
                .ok_or(WindowError::UnknownWindow(id))
        }

        pub fn is_alive(&self, id: WindowId) -> Result<bool, WindowError> {
            let hwnd = self.native_handle(id)?;
            // SAFETY: `IsWindow` safely validates any HWND value.
            let os_alive = unsafe { IsWindow(hwnd) != 0 };
            let flag = self
                .shared
                .queues
                .borrow()
                .get(&hwnd)
                .map(|x| x.alive)
                .unwrap_or(false);
            Ok(os_alive && flag)
        }

        pub fn post_key(&self, id: WindowId, code: u32, down: bool) -> Result<(), WindowError> {
            let hwnd = self.native_handle(id)?;
            let msg = if down { WM_KEYDOWN } else { WM_KEYUP };
            // SAFETY: `hwnd` is an owned window handle and `PostMessageW` posts a value message with no pointer payload.
            let ok = unsafe { PostMessageW(hwnd, msg, code as usize, 1) };
            if ok == 0 {
                return Err(WindowError::OsError("PostMessageW key failed".into()));
            }
            Ok(())
        }

        pub fn post_mouse_move(&self, id: WindowId, x: i32, y: i32) -> Result<(), WindowError> {
            let hwnd = self.native_handle(id)?;
            let lp = (((y as i16 as u16) as isize) << 16) | ((x as i16 as u16) as isize);
            // SAFETY: `hwnd` is an owned window handle and `PostMessageW` posts a packed coordinate message.
            let ok = unsafe { PostMessageW(hwnd, WM_MOUSEMOVE, 0, lp) };
            if ok == 0 {
                return Err(WindowError::OsError(
                    "PostMessageW mouse move failed".into(),
                ));
            }
            Ok(())
        }

        pub fn post_latency_probe(&self, id: WindowId, x: i32, y: i32) -> Result<u64, WindowError> {
            let hwnd = self.native_handle(id)?;
            let t0_us = self.shared.clock.now_us();
            let lp = (((y as i16 as u16) as isize) << 16) | ((x as i16 as u16) as isize);
            // SAFETY: `hwnd` is an owned window handle and `PostMessageW` posts scalar timestamp and coordinate values.
            let ok = unsafe { PostMessageW(hwnd, WM_APP_LATENCY_PROBE, t0_us as usize, lp) };
            if ok == 0 {
                return Err(WindowError::OsError(
                    "PostMessageW latency probe failed".into(),
                ));
            }
            Ok(t0_us)
        }

        pub fn post_close(&self, id: WindowId) -> Result<(), WindowError> {
            let hwnd = self.native_handle(id)?;
            // SAFETY: `hwnd` is an owned window handle and `PostMessageW` posts `WM_CLOSE` with no pointer payload.
            let ok = unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
            if ok == 0 {
                return Err(WindowError::OsError("PostMessageW close failed".into()));
            }
            Ok(())
        }

        pub fn pump_messages(&self) {
            let mut msg = Msg::default();
            // SAFETY: `msg` is initialized on the stack for `PeekMessageW`.
            while unsafe { PeekMessageW(&mut msg, 0, 0, 0, PM_REMOVE) } != 0 {
                // SAFETY: `msg` was populated by `PeekMessageW` and is dispatched on the owning UI thread.
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }

        pub fn take_events(&self, id: WindowId) -> Result<Vec<InputEvent>, WindowError> {
            let hwnd = self.native_handle(id)?;
            let mut map = self.shared.queues.borrow_mut();
            let entry = map.get_mut(&hwnd).ok_or(WindowError::UnknownWindow(id))?;
            Ok(core::mem::take(&mut entry.events))
        }
    }

    impl Drop for WindowHost {
        fn drop(&mut self) {
            for (_, hwnd) in self.id_to_hwnd.drain() {
                // SAFETY: Clears `GWLP_USERDATA` before destroying `hwnd` so `wnd_proc` never dereferences `self.shared` after drop.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    DestroyWindow(hwnd);
                }
            }
            self.pump_messages();
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    pub use crate::host::WindowHost;
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use super::*;

    pub struct WindowHost;

    impl WindowHost {
        pub fn new() -> Result<Self, WindowError> {
            Err(WindowError::Unsupported)
        }
        pub fn clock(&self) -> &QpcClock {
            unreachable!()
        }
        pub fn create_window(
            &mut self,
            _title: &str,
            _w: i32,
            _h: i32,
        ) -> Result<WindowId, WindowError> {
            Err(WindowError::Unsupported)
        }
        pub fn native_handle(&self, id: WindowId) -> Result<isize, WindowError> {
            Err(WindowError::UnknownWindow(id))
        }
        pub fn is_alive(&self, id: WindowId) -> Result<bool, WindowError> {
            Err(WindowError::UnknownWindow(id))
        }
        pub fn post_key(&self, _id: WindowId, _code: u32, _down: bool) -> Result<(), WindowError> {
            Err(WindowError::Unsupported)
        }
        pub fn post_mouse_move(&self, _id: WindowId, _x: i32, _y: i32) -> Result<(), WindowError> {
            Err(WindowError::Unsupported)
        }
        pub fn post_latency_probe(
            &self,
            _id: WindowId,
            _x: i32,
            _y: i32,
        ) -> Result<u64, WindowError> {
            Err(WindowError::Unsupported)
        }
        pub fn post_close(&self, _id: WindowId) -> Result<(), WindowError> {
            Err(WindowError::Unsupported)
        }
        pub fn pump_messages(&self) {}
        pub fn take_events(&self, id: WindowId) -> Result<Vec<InputEvent>, WindowError> {
            Err(WindowError::UnknownWindow(id))
        }
    }
}

pub use imp::WindowHost;

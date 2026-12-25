//! Canonical desktop window, message pump, pen/pointer input capture, and software blitter
//! shared by `render`, `game-runtime`, and `desktop-studio`.
//! Uses Win32 on Windows and dynamically loaded SDL3 on Linux.

use crate::events::{GamepadAxis, GamepadButton, MouseButton};
use crate::gamepad::GamepadKind;
use core::ffi::c_void;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopPlacement {
    Normal,
    OffScreen,
    Minimised,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeWindowHandle {
    Win32 {
        hwnd: isize,
        hinstance: isize,
    },
    Wayland {
        display: *mut c_void,
        surface: *mut c_void,
    },
    Xlib {
        display: *mut c_void,
        window: u64,
        screen: i32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopWindowOptions {
    pub class_name: &'static str,
    pub use_arrow_cursor: bool,
    pub offscreen_tool_ex_style: bool,
    pub global_message_pump: bool,
}

impl Default for DesktopWindowOptions {
    fn default() -> Self {
        Self {
            class_name: "BroadswordDesktopWindow",
            use_arrow_cursor: true,
            offscreen_tool_ex_style: true,
            global_message_pump: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DesktopEvent {
    Close,
    KillFocus,
    KeyDown {
        vk: usize,
        is_repeat: bool,
        ctrl: bool,
        shift: bool,
        t0_us: u64,
    },
    KeyUp {
        vk: usize,
    },
    Char(char),
    PointerPen {
        x: i32,
        y: i32,
        pressure: f32,
        tilt_x: i16,
        tilt_y: i16,
        t0_us: u64,
    },
    PointerUp,
    Pen(crate::pen::PenSample),
    PointerCancel,
    MouseButton {
        button: MouseButton,
        down: bool,
        x: i32,
        y: i32,
        shift: bool,
        t0_us: u64,
    },
    MouseMove {
        x: i32,
        y: i32,
        lbutton: bool,
        rbutton: bool,
        mbutton: bool,
        shift: bool,
        t0_us: u64,
    },
    /// How far the mouse went, in pixels, while the window holds it.
    MouseMotion {
        dx: f32,
        dy: f32,
    },
    MouseWheel {
        delta: i16,
    },
    GamepadAxis {
        gamepad: u32,
        axis: GamepadAxis,
        value: i16,
        normalized: f32,
        t0_us: u64,
    },
    GamepadButton {
        gamepad: u32,
        button: GamepadButton,
        down: bool,
        t0_us: u64,
    },
    /// A gamepad is there, or something about it changed. A new window hears of all that were there
    /// before. It may come more than once for the same gamepad.
    GamepadConnected {
        gamepad: u32,
        kind: GamepadKind,
    },
    /// Its number does not come back, even if the same gamepad does.
    GamepadRemoved {
        gamepad: u32,
    },
}

#[cfg(windows)]
mod imp {
    use super::{DesktopEvent, DesktopPlacement, DesktopWindowOptions, NativeWindowHandle};
    use crate::events::MouseButton;
    use crate::latency::{Clock, QpcClock};
    use crate::pen::{
        PenPhase, PenSample, PenTimeSource, decode_pen_pressure, decode_pen_rotation,
        decode_pen_tilt, is_promoted_pen,
    };
    use crate::win32_mouse::{HeldMouse, Told};
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::marker::PhantomData;
    use std::sync::atomic::{AtomicBool, Ordering};

    type Hwnd = isize;

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize>,
        cls_extra: i32,
        wnd_extra: i32,
        instance: isize,
        icon: isize,
        cursor: isize,
        background: isize,
        menu_name: *const u16,
        class_name: *const u16,
        icon_sm: isize,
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
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: Point,
        private: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        size: u32,
        width: i32,
        height: i32,
        planes: u16,
        bit_count: u16,
        compression: u32,
        size_image: u32,
        x_pels: i32,
        y_pels: i32,
        clr_used: u32,
        clr_important: u32,
    }

    #[repr(C)]
    struct BitmapInfo {
        header: BitmapInfoHeader,
        colors: [u32; 1],
    }

    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)]
    struct PointerInfo {
        pointer_type: u32,
        pointer_id: u32,
        frame_id: u32,
        pointer_flags: u32,
        source_device: isize,
        hwnd_target: Hwnd,
        pt_pixel: Point,
        pt_himetric: Point,
        pt_pixel_raw: Point,
        pt_himetric_raw: Point,
        dw_time: u32,
        history_count: u32,
        input_data: i32,
        dw_key_states: u32,
        performance_count: u64,
        button_change_type: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)]
    struct PointerPenInfo {
        pointer_info: PointerInfo,
        pen_flags: u32,
        pen_mask: u32,
        pressure: u32,
        rotation: u32,
        tilt_x: i32,
        tilt_y: i32,
    }

    #[allow(clashing_extern_declarations)]
    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(class: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            title: *const u16,
            style: u32,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            parent: Hwnd,
            menu: isize,
            instance: isize,
            param: *mut c_void,
        ) -> Hwnd;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
        fn PeekMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32, remove: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn GetDC(hwnd: Hwnd) -> isize;
        fn ReleaseDC(hwnd: Hwnd, hdc: isize) -> i32;
        fn AdjustWindowRectEx(rect: *mut Rect, style: u32, menu: i32, ex_style: u32) -> i32;
        fn SetWindowLongPtrW(hwnd: Hwnd, index: i32, value: isize) -> isize;
        fn GetWindowLongPtrW(hwnd: Hwnd, index: i32) -> isize;
        fn LoadCursorW(instance: isize, cursor_name: usize) -> isize;
        fn IsIconic(hwnd: Hwnd) -> i32;
        fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
        fn SetWindowPos(
            hwnd: Hwnd,
            insert_after: Hwnd,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            flags: u32,
        ) -> i32;
        fn GetKeyState(n_virt_key: i32) -> i16;
        fn GetAsyncKeyState(vk: i32) -> i16;
        fn GetFocus() -> Hwnd;
        fn GetForegroundWindow() -> Hwnd;
        fn ScreenToClient(hwnd: Hwnd, point: *mut Point) -> i32;
        fn GetMessageExtraInfo() -> isize;
        fn GetPointerType(pointer_id: u32, pointer_type: *mut u32) -> i32;
        fn GetPointerPenInfo(pointer_id: u32, pen_info: *mut PointerPenInfo) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn StretchDIBits(
            hdc: isize,
            x_dest: i32,
            y_dest: i32,
            w_dest: i32,
            h_dest: i32,
            x_src: i32,
            y_src: i32,
            w_src: i32,
            h_src: i32,
            bits: *const c_void,
            info: *const BitmapInfo,
            usage: u32,
            rop: u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
        fn SetDefaultDllDirectories(directory_flags: u32) -> i32;
    }

    const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x0000_1000;

    fn harden_process_dll_search() {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            // SAFETY: Restricts default Win32 DLL search paths away from CWD once at startup.
            unsafe {
                let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
            }
        });
    }

    const WM_KILLFOCUS: u32 = 0x0008;
    const WM_CLOSE: u32 = 0x0010;
    const WM_KEYDOWN: u32 = 0x0100;
    const WM_KEYUP: u32 = 0x0101;
    const WM_CHAR: u32 = 0x0102;
    const WM_SYSKEYDOWN: u32 = 0x0104;
    const WM_SYSKEYUP: u32 = 0x0105;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_RBUTTONDOWN: u32 = 0x0204;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_MBUTTONDOWN: u32 = 0x0207;
    const WM_MBUTTONUP: u32 = 0x0208;
    const WM_MOUSEWHEEL: u32 = 0x020A;
    const WM_POINTERUPDATE: u32 = 0x0245;
    const WM_POINTERDOWN: u32 = 0x0246;
    const WM_POINTERUP: u32 = 0x0247;
    const WM_CANCELMODE: u32 = 0x001f;
    const WM_CAPTURECHANGED: u32 = 0x0215;
    const WM_POINTERCAPTURECHANGED: u32 = 0x024c;
    const POINTER_FLAG_CANCELED: u32 = 0x8000;
    const POINTER_FLAG_INCONTACT: u32 = 0x0004;
    const PT_PEN: u32 = 3;
    const PEN_MASK_PRESSURE: u32 = 0x0001;
    const PEN_MASK_ROTATION: u32 = 0x0002;
    const PEN_MASK_TILT_X: u32 = 0x0004;
    const PEN_MASK_TILT_Y: u32 = 0x0008;

    const MK_LBUTTON: usize = 0x0001;
    const MK_RBUTTON: usize = 0x0002;
    const MK_SHIFT: usize = 0x0004;
    const MK_MBUTTON: usize = 0x0010;
    const PM_REMOVE: u32 = 1;
    const GWLP_USERDATA: i32 = -21;
    const GWL_STYLE: i32 = -16;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_FRAMECHANGED: u32 = 0x0020;
    const SW_SHOWNORMAL: i32 = 1;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const SW_SHOWMINNOACTIVE: i32 = 7;

    const WS_OVERLAPPED: u32 = 0;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_SYSMENU: u32 = 0x0008_0000;
    const WS_MINIMIZEBOX: u32 = 0x0002_0000;
    const WS_THICKFRAME: u32 = 0x0004_0000;
    const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;

    const IDC_ARROW: usize = 32512;
    const ERROR_CLASS_ALREADY_EXISTS: i32 = 1410;
    const SRCCOPY: u32 = 0x00CC_0020;
    const OFFSCREEN_POSITION: i32 = -32000;
    const CW_USEDEFAULT: i32 = i32::MIN;

    struct WindowState {
        close_requested: AtomicBool,
        clock: QpcClock,
        events: RefCell<Vec<DesktopEvent>>,
        direct_pen: std::cell::Cell<bool>,
        mouse: HeldMouse,
    }

    impl WindowState {
        fn new() -> Self {
            Self {
                close_requested: AtomicBool::new(false),
                clock: QpcClock::new(),
                events: RefCell::new(Vec::new()),
                direct_pen: std::cell::Cell::new(false),
                mouse: HeldMouse::default(),
            }
        }

        fn push(&self, ev: DesktopEvent) {
            self.events.borrow_mut().push(ev);
        }
    }

    /// Fills in where a pen touches and how hard. `None` while it hovers.
    pub(crate) fn contact(
        hwnd: Hwnd,
        clock: &QpcClock,
        msg: u32,
        sample: PenSample,
    ) -> Option<PenSample> {
        let mut info = PointerPenInfo::default();
        // SAFETY: info has the POINTER_PEN_INFO layout and is writable.
        if unsafe { GetPointerPenInfo(sample.id, &mut info) } == 0 {
            return None;
        }
        decode_contact(hwnd, clock, msg, sample, info)
    }

    fn decode_contact(
        hwnd: Hwnd,
        clock: &QpcClock,
        msg: u32,
        mut sample: PenSample,
        info: PointerPenInfo,
    ) -> Option<PenSample> {
        let flags = info.pointer_info.pointer_flags;
        if flags & POINTER_FLAG_CANCELED != 0 || flags & POINTER_FLAG_INCONTACT == 0 {
            return None;
        }
        let mut point = info.pointer_info.pt_pixel;
        // SAFETY: hwnd owns this message and point is writable.
        if unsafe { ScreenToClient(hwnd, &mut point) } == 0 {
            return None;
        }
        sample.phase = if msg == WM_POINTERDOWN {
            PenPhase::Down
        } else {
            PenPhase::Move
        };
        sample.x = point.x;
        sample.y = point.y;
        sample.pressure = if info.pen_mask & PEN_MASK_PRESSURE != 0 {
            decode_pen_pressure(info.pressure as i32).ok()?
        } else {
            1.0
        };
        if info.pen_mask & PEN_MASK_ROTATION != 0 {
            sample.rotation = decode_pen_rotation(info.rotation as i32).ok()?;
        }
        if info.pen_mask & PEN_MASK_TILT_X != 0 {
            sample.tilt_x = decode_pen_tilt(info.tilt_x).ok()?;
        }
        if info.pen_mask & PEN_MASK_TILT_Y != 0 {
            sample.tilt_y = decode_pen_tilt(info.tilt_y).ok()?;
        }
        if let Some(us) = clock.pointer_us(info.pointer_info.performance_count, sample.t0_us) {
            sample.t0_us = us;
            sample.source = PenTimeSource::PointerQpc;
        }
        Some(sample)
    }

    fn decode_lparam_xy(lparam: isize) -> (i32, i32) {
        let x = (lparam as u16) as i16 as i32;
        let y = ((lparam >> 16) as u16) as i16 as i32;
        (x, y)
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: Hwnd,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        // SAFETY: Reading `GWLP_USERDATA` from the Win32 `hwnd` passed to `wnd_proc` is valid.
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState };
        if !ptr.is_null() {
            // SAFETY: `GWLP_USERDATA` points to `DesktopWindow::state`, which is cleared before `DestroyWindow` in `Drop`.
            let state = unsafe { &*ptr };
            match state.mouse.message(hwnd, msg, wparam, lparam) {
                Some(Told::Moved(dx, dy)) => state.push(DesktopEvent::MouseMotion { dx, dy }),
                Some(Told::Answer(answer)) => return answer,
                None => {}
            }
            match msg {
                WM_CLOSE => {
                    state.close_requested.store(true, Ordering::SeqCst);
                    state.push(DesktopEvent::Close);
                    return 0;
                }
                WM_KILLFOCUS => {
                    state.push(DesktopEvent::KillFocus);
                    return 0;
                }
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    let t0_us = state.clock.now_us();
                    let is_repeat = (lparam & (1 << 30)) != 0;
                    // SAFETY: `GetKeyState` takes a Win32 virtual-key constant and has no pointer preconditions.
                    let ctrl = unsafe { GetKeyState(0x11) } < 0;
                    // SAFETY: `GetKeyState` takes a Win32 virtual-key constant and has no pointer preconditions.
                    let shift = unsafe { GetKeyState(0x10) } < 0;
                    state.push(DesktopEvent::KeyDown {
                        vk: wparam,
                        is_repeat,
                        ctrl,
                        shift,
                        t0_us,
                    });
                    return 0;
                }
                WM_KEYUP | WM_SYSKEYUP => {
                    state.push(DesktopEvent::KeyUp { vk: wparam });
                    return 0;
                }
                WM_CHAR => {
                    if (0x20..=0x7E).contains(&wparam) {
                        state.push(DesktopEvent::Char(wparam as u8 as char));
                        return 0;
                    }
                }
                WM_CANCELMODE | WM_CAPTURECHANGED if state.direct_pen.get() => {
                    state.push(DesktopEvent::PointerCancel);
                }
                WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERCAPTURECHANGED
                    if state.direct_pen.get() =>
                {
                    let dispatch = state.clock.now_us();
                    let id = (wparam & 0xffff) as u32;
                    let mut ptype = 0;
                    // SAFETY: id comes from WPARAM and ptype is writable.
                    let known = unsafe { GetPointerType(id, &mut ptype) } != 0;
                    if msg == WM_POINTERCAPTURECHANGED || !known || ptype == PT_PEN {
                        let mut sample = PenSample {
                            id,
                            phase: PenPhase::Cancel,
                            x: 0,
                            y: 0,
                            pressure: 0.0,
                            tilt_x: 0,
                            tilt_y: 0,
                            rotation: 0,
                            t0_us: dispatch,
                            source: PenTimeSource::DispatchQpc,
                        };
                        if known && ptype == PT_PEN {
                            if msg == WM_POINTERUP {
                                sample.phase = PenPhase::Up;
                            } else if msg != WM_POINTERCAPTURECHANGED {
                                sample = contact(hwnd, &state.clock, msg, sample).unwrap_or(sample);
                            }
                        }
                        state.push(DesktopEvent::Pen(sample));
                        if ptype == PT_PEN {
                            return 0;
                        }
                    }
                }
                WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
                    if state.direct_pen.get()
                        // SAFETY: reads metadata for this thread's current message.
                        && is_promoted_pen(unsafe { GetMessageExtraInfo() } as usize) =>
                {
                    return 0;
                }
                WM_POINTERDOWN | WM_POINTERUPDATE => {
                    let t0_us = state.clock.now_us();
                    let pointer_id = (wparam & 0xFFFF) as u32;
                    let mut ptype = 0u32;
                    // SAFETY: `&mut ptype` is a valid out-pointer for `GetPointerType`.
                    if unsafe { GetPointerType(pointer_id, &mut ptype) } != 0 && ptype == PT_PEN {
                        let mut info = PointerPenInfo::default();
                        // SAFETY: `&mut info` is a valid initialized `PointerPenInfo` out-pointer for `GetPointerPenInfo`.
                        if unsafe { GetPointerPenInfo(pointer_id, &mut info) } != 0 {
                            let pressure = if (info.pen_mask & PEN_MASK_PRESSURE) != 0 {
                                decode_pen_pressure(info.pressure as i32)
                                    .unwrap_or(1.0)
                                    .clamp(0.05, 1.0)
                            } else {
                                1.0
                            };
                            let tilt_x = if (info.pen_mask & PEN_MASK_TILT_X) != 0 {
                                decode_pen_tilt(info.tilt_x).unwrap_or(0)
                            } else {
                                0
                            };
                            let tilt_y = if (info.pen_mask & PEN_MASK_TILT_Y) != 0 {
                                decode_pen_tilt(info.tilt_y).unwrap_or(0)
                            } else {
                                0
                            };
                            state.push(DesktopEvent::PointerPen {
                                x: info.pointer_info.pt_pixel.x,
                                y: info.pointer_info.pt_pixel.y,
                                pressure,
                                tilt_x,
                                tilt_y,
                                t0_us,
                            });
                        }
                    }
                }
                WM_POINTERUP => {
                    state.push(DesktopEvent::PointerUp);
                }
                WM_LBUTTONDOWN | WM_LBUTTONUP => {
                    let t0_us = state.clock.now_us();
                    let (x, y) = decode_lparam_xy(lparam);
                    let shift = (wparam & MK_SHIFT) != 0;
                    state.push(DesktopEvent::MouseButton {
                        button: MouseButton::Left,
                        down: msg == WM_LBUTTONDOWN,
                        x,
                        y,
                        shift,
                        t0_us,
                    });
                    return 0;
                }
                WM_RBUTTONDOWN | WM_RBUTTONUP => {
                    let t0_us = state.clock.now_us();
                    let (x, y) = decode_lparam_xy(lparam);
                    let shift = (wparam & MK_SHIFT) != 0;
                    state.push(DesktopEvent::MouseButton {
                        button: MouseButton::Right,
                        down: msg == WM_RBUTTONDOWN,
                        x,
                        y,
                        shift,
                        t0_us,
                    });
                    return 0;
                }
                WM_MBUTTONDOWN | WM_MBUTTONUP => {
                    let t0_us = state.clock.now_us();
                    let (x, y) = decode_lparam_xy(lparam);
                    let shift = (wparam & MK_SHIFT) != 0;
                    state.push(DesktopEvent::MouseButton {
                        button: MouseButton::Middle,
                        down: msg == WM_MBUTTONDOWN,
                        x,
                        y,
                        shift,
                        t0_us,
                    });
                    return 0;
                }
                WM_MOUSEWHEEL => {
                    let delta = ((wparam >> 16) as u16) as i16;
                    if delta != 0 {
                        state.push(DesktopEvent::MouseWheel { delta });
                    }
                    return 0;
                }
                WM_MOUSEMOVE => {
                    let t0_us = state.clock.now_us();
                    let (x, y) = decode_lparam_xy(lparam);
                    state.push(DesktopEvent::MouseMove {
                        x,
                        y,
                        lbutton: (wparam & MK_LBUTTON) != 0,
                        rbutton: (wparam & MK_RBUTTON) != 0,
                        mbutton: (wparam & MK_MBUTTON) != 0,
                        shift: (wparam & MK_SHIFT) != 0,
                        t0_us,
                    });
                    return 0;
                }
                _ => {}
            }
        }
        // SAFETY: Forwards unhandled Win32 messages to `DefWindowProcW` with `wnd_proc`'s exact arguments.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub struct DesktopWindow {
        hwnd: Hwnd,
        hinstance: isize,
        width: usize,
        height: usize,
        global_message_pump: bool,
        state: Box<WindowState>,
        _not_send: PhantomData<*const ()>,
    }

    impl DesktopWindow {
        pub fn open(
            title: &str,
            width: usize,
            height: usize,
            placement: DesktopPlacement,
            opts: DesktopWindowOptions,
        ) -> Result<Self, String> {
            harden_process_dll_search();
            if width == 0 || height == 0 || width > i32::MAX as usize || height > i32::MAX as usize
            {
                return Err(format!("window size {width}x{height} is invalid"));
            }
            // SAFETY: Win32 window registration/creation with valid UTF-16 strings, initialized `WndClassExW`/`Rect`, and `state` attached via `GWLP_USERDATA` until `Drop`.
            unsafe {
                let hinstance = GetModuleHandleW(std::ptr::null());
                let class_name = wide(opts.class_name);
                let cursor = if opts.use_arrow_cursor {
                    LoadCursorW(0, IDC_ARROW)
                } else {
                    0
                };
                let class = WndClassExW {
                    cb_size: std::mem::size_of::<WndClassExW>() as u32,
                    style: 0,
                    wnd_proc: Some(wnd_proc),
                    cls_extra: 0,
                    wnd_extra: 0,
                    instance: hinstance,
                    icon: 0,
                    cursor,
                    background: 0,
                    menu_name: std::ptr::null(),
                    class_name: class_name.as_ptr(),
                    icon_sm: 0,
                };
                if RegisterClassExW(&class) == 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS) {
                        return Err(format!("RegisterClassExW failed: {err}"));
                    }
                }

                let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
                let ex_style = match placement {
                    DesktopPlacement::OffScreen if opts.offscreen_tool_ex_style => {
                        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
                    }
                    _ => 0,
                };
                let mut rect = Rect {
                    left: 0,
                    top: 0,
                    right: width as i32,
                    bottom: height as i32,
                };
                AdjustWindowRectEx(&mut rect, style, 0, ex_style);

                let (x, y) = match placement {
                    DesktopPlacement::OffScreen => (OFFSCREEN_POSITION, OFFSCREEN_POSITION),
                    DesktopPlacement::Normal | DesktopPlacement::Minimised => {
                        (CW_USEDEFAULT, CW_USEDEFAULT)
                    }
                };
                let title_w = wide(title);
                let hwnd = CreateWindowExW(
                    ex_style,
                    class_name.as_ptr(),
                    title_w.as_ptr(),
                    style,
                    x,
                    y,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    0,
                    0,
                    hinstance,
                    std::ptr::null_mut(),
                );
                if hwnd == 0 {
                    return Err(format!(
                        "CreateWindowExW failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }

                let state = Box::new(WindowState::new());
                SetWindowLongPtrW(
                    hwnd,
                    GWLP_USERDATA,
                    (&*state as *const WindowState) as isize,
                );
                ShowWindow(
                    hwnd,
                    match placement {
                        DesktopPlacement::Normal => SW_SHOWNORMAL,
                        DesktopPlacement::OffScreen => SW_SHOWNOACTIVATE,
                        DesktopPlacement::Minimised => SW_SHOWMINNOACTIVE,
                    },
                );

                Ok(Self {
                    hwnd,
                    hinstance,
                    width,
                    height,
                    global_message_pump: opts.global_message_pump,
                    state,
                    _not_send: PhantomData,
                })
            }
        }

        pub fn hwnd(&self) -> isize {
            self.hwnd
        }

        pub fn hinstance(&self) -> isize {
            self.hinstance
        }

        pub fn native_handle(&self) -> NativeWindowHandle {
            NativeWindowHandle::Win32 {
                hwnd: self.hwnd,
                hinstance: self.hinstance,
            }
        }

        pub fn backend_name(&self) -> &'static str {
            "win32"
        }

        pub fn set_text_input(&self, _enabled: bool) {}

        /// Hides the mouse, keeps it in the window and reports it as [`DesktopEvent::MouseMotion`],
        /// or gives it back. Other windows are never disturbed: without the focus it is free.
        pub fn hold_mouse(&self, held: bool) {
            self.state.mouse.hold(self.hwnd, held);
        }

        pub fn mark_gpu_surface_created(&self) {}

        pub fn width(&self) -> usize {
            self.width
        }

        pub fn height(&self) -> usize {
            self.height
        }

        /// Current client area in pixels, or `None` while the window is minimised. Swapchains
        /// follow this rather than `width` and `height`, which stay at the opened size.
        pub fn drawable_size(&self) -> Option<(u32, u32)> {
            let mut rect = Rect::default();
            // SAFETY: `self.hwnd` is a live window owned by this thread and `rect` is writable.
            let ok =
                unsafe { IsIconic(self.hwnd) == 0 && GetClientRect(self.hwnd, &mut rect) != 0 };
            let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
            (ok && w > 0 && h > 0).then_some((w as u32, h as u32))
        }

        /// Let the user resize and maximise a window opened at a fixed size. Only for hosts
        /// whose renderer follows `drawable_size`. The larger frame keeps the outer size, so
        /// the client area shrinks slightly until the host reads the new size.
        pub fn allow_resize(&self) {
            // SAFETY: `self.hwnd` is a live window owned by this thread. The style change adds
            // frame bits only and SWP_FRAMECHANGED makes the system recompute the client area.
            unsafe {
                let style = GetWindowLongPtrW(self.hwnd, GWL_STYLE);
                let resizable = (WS_THICKFRAME | WS_MAXIMIZEBOX) as isize;
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, style | resizable);
                SetWindowPos(
                    self.hwnd,
                    0,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }

        /// Opt in to contact events instead of pen-promoted mouse messages.
        pub fn enable_direct_pen(&self) {
            self.state.direct_pen.set(true);
        }

        pub fn clock(&self) -> &QpcClock {
            &self.state.clock
        }

        pub fn close_requested(&self) -> bool {
            self.state.close_requested.load(Ordering::SeqCst)
        }

        /// WM_CLOSE is deferred. Keep the window alive while the host confirms.
        pub fn cancel_close(&mut self) {
            self.state.close_requested.store(false, Ordering::SeqCst);
        }

        pub fn has_focus(&self) -> bool {
            // SAFETY: `GetFocus` and `GetForegroundWindow` have no pointer preconditions.
            unsafe { GetFocus() == self.hwnd && GetForegroundWindow() == self.hwnd }
        }

        pub fn is_foreground_key_down(&self, vk: i32) -> bool {
            // SAFETY: `GetForegroundWindow` and `GetAsyncKeyState` have no pointer preconditions.
            unsafe {
                GetForegroundWindow() == self.hwnd && (GetAsyncKeyState(vk) as u16 & 0x8000) != 0
            }
        }

        pub fn pump_events(&mut self) -> Vec<DesktopEvent> {
            let filter_hwnd = if self.global_message_pump {
                0
            } else {
                self.hwnd
            };
            // SAFETY: `msg` is initialized and `self.hwnd` is a live window owned by this thread.
            unsafe {
                let mut msg = Msg::default();
                while PeekMessageW(&mut msg, filter_hwnd, 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            self.state.events.borrow_mut().drain(..).collect()
        }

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
            // SAFETY: `self.hwnd` is a live window handle owned by this `DesktopWindow`.
            if unsafe { IsIconic(self.hwnd) } != 0 {
                return Ok(());
            }
            let info = BitmapInfo {
                header: BitmapInfoHeader {
                    size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    width: self.width as i32,
                    height: -(self.height as i32),
                    planes: 1,
                    bit_count: 32,
                    compression: 0,
                    size_image: 0,
                    x_pels: 0,
                    y_pels: 0,
                    clr_used: 0,
                    clr_important: 0,
                },
                colors: [0],
            };
            // SAFETY: `self.hwnd` is valid, `bgra_bytes.len() == width * height * 4` matches `info`, and `hdc` is released after `StretchDIBits`.
            unsafe {
                let hdc = GetDC(self.hwnd);
                if hdc == 0 {
                    return Err("GetDC failed".to_string());
                }
                let lines = StretchDIBits(
                    hdc,
                    0,
                    0,
                    self.width as i32,
                    self.height as i32,
                    0,
                    0,
                    self.width as i32,
                    self.height as i32,
                    bgra_bytes.as_ptr() as *const c_void,
                    &info,
                    0,
                    SRCCOPY,
                );
                ReleaseDC(self.hwnd, hdc);
                if lines == 0 {
                    return Err("StretchDIBits copied no scan lines".to_string());
                }
            }
            Ok(())
        }
    }

    impl Drop for DesktopWindow {
        fn drop(&mut self) {
            // SAFETY: Clears `GWLP_USERDATA` before destroying `self.hwnd` so `wnd_proc` cannot dereference `self.state` during or after `DestroyWindow`.
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
    }

    #[cfg(all(test, target_pointer_width = "64"))]
    mod tests {
        use super::*;

        #[test]
        fn pen_screen_coordinates_and_contact_flags_are_decoded_on_the_receiving_window() {
            #[link(name = "user32")]
            unsafe extern "system" {
                fn ClientToScreen(hwnd: Hwnd, point: *mut Point) -> i32;
            }
            let window = DesktopWindow::open(
                "Pen input test",
                320,
                280,
                DesktopPlacement::OffScreen,
                DesktopWindowOptions::default(),
            )
            .unwrap();
            let sample = PenSample {
                id: 7,
                phase: PenPhase::Cancel,
                x: 0,
                y: 0,
                pressure: 0.0,
                tilt_x: 0,
                tilt_y: 0,
                rotation: 0,
                t0_us: 320,
                source: PenTimeSource::DispatchQpc,
            };
            let decode = |flags| {
                let mut point = Point { x: 33, y: 145 };
                // SAFETY: the test owns this offscreen window and the writable point.
                assert_ne!(unsafe { ClientToScreen(window.hwnd(), &mut point) }, 0);
                assert_ne!((point.x, point.y), (33, 145));
                let info = PointerPenInfo {
                    pointer_info: PointerInfo {
                        pt_pixel: point,
                        pointer_flags: flags,
                        ..Default::default()
                    },
                    pen_mask: PEN_MASK_PRESSURE
                        | PEN_MASK_ROTATION
                        | PEN_MASK_TILT_X
                        | PEN_MASK_TILT_Y,
                    pressure: 16,
                    rotation: 270,
                    tilt_x: -45,
                    tilt_y: 60,
                    ..Default::default()
                };
                decode_contact(window.hwnd(), window.clock(), WM_POINTERDOWN, sample, info)
            };
            let contact = decode(POINTER_FLAG_INCONTACT).unwrap();
            assert_eq!(
                (contact.x, contact.y, contact.phase),
                (33, 145, PenPhase::Down)
            );
            assert_eq!(
                (
                    contact.pressure,
                    contact.tilt_x,
                    contact.tilt_y,
                    contact.rotation,
                ),
                (0.015625, -45, 60, 270)
            );
            assert_eq!(
                (contact.t0_us, contact.source),
                (320, PenTimeSource::DispatchQpc)
            );
            assert_eq!(decode(0), None, "hover cannot paint");
            assert_eq!(decode(POINTER_FLAG_INCONTACT | POINTER_FLAG_CANCELED), None);
        }

        #[test]
        fn pointer_pen_info_matches_win64_abi_size() {
            assert_eq!(std::mem::size_of::<PointerInfo>(), 96);
            assert_eq!(std::mem::size_of::<PointerPenInfo>(), 120);
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    pub use crate::linux::window::LinuxDesktopWindow as DesktopWindow;
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use super::{DesktopEvent, DesktopPlacement, DesktopWindowOptions, NativeWindowHandle};
    use crate::latency::QpcClock;

    pub struct DesktopWindow;

    impl DesktopWindow {
        pub fn open(
            _title: &str,
            _width: usize,
            _height: usize,
            _placement: DesktopPlacement,
            _opts: DesktopWindowOptions,
        ) -> Result<Self, String> {
            Err("Win32 windowing requires Windows".to_string())
        }

        pub fn hwnd(&self) -> isize {
            0
        }

        pub fn hinstance(&self) -> isize {
            0
        }

        pub fn native_handle(&self) -> NativeWindowHandle {
            NativeWindowHandle::Win32 {
                hwnd: 0,
                hinstance: 0,
            }
        }

        pub fn backend_name(&self) -> &'static str {
            "unsupported"
        }

        pub fn set_text_input(&self, _enabled: bool) {}

        pub fn hold_mouse(&self, _held: bool) {}

        pub fn mark_gpu_surface_created(&self) {}

        pub fn width(&self) -> usize {
            0
        }

        pub fn height(&self) -> usize {
            0
        }

        pub fn drawable_size(&self) -> Option<(u32, u32)> {
            None
        }

        pub fn allow_resize(&self) {}

        pub fn enable_direct_pen(&self) {}

        pub fn clock(&self) -> &QpcClock {
            unreachable!("DesktopWindow unsupported on non-Windows")
        }

        pub fn close_requested(&self) -> bool {
            true
        }

        pub fn cancel_close(&mut self) {}

        pub fn has_focus(&self) -> bool {
            false
        }

        pub fn is_foreground_key_down(&self, _vk: i32) -> bool {
            false
        }

        pub fn pump_events(&mut self) -> Vec<DesktopEvent> {
            vec![DesktopEvent::Close]
        }

        pub fn present_bgra(
            &self,
            _bgra_bytes: &[u8],
            _width: usize,
            _height: usize,
        ) -> Result<(), String> {
            Err("Win32 windowing requires Windows".to_string())
        }
    }
}

pub use imp::DesktopWindow;
#[cfg(windows)]
pub(crate) use imp::contact as win32_pen_contact;

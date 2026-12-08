//! Raw Win32 FFI desktop window host (`user32` + `gdi32` + `kernel32`) with zero external crates.

use studio_shell::StudioId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Visible interactive window (default when launched by user).
    Normal,
    /// Off-screen without activation (`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`) for CI/smoke tests.
    OffScreen,
    /// Minimized without activation.
    Minimised,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HostEvent {
    SelectStudio(StudioId),
    OrbitDelta { dyaw: f32, dpitch: f32 },
    ZoomFactor(f32),
    ToggleAdaptive,
    CycleAdaptiveViz,
    ToggleSculptMode,
    CyclePlacementTool,
    Undo,
    Redo,
    DeleteSelected,
    SaveLevel,
    LoadLevel,
    TogglePlaytest,
    PlaytestMove { forward: f32, right: f32 },
    ExportAndPlayLevel,
    ToggleGpuVisBuffer,
    AdjustBrushRadius(f32),
    AdjustBrushStrength(f32),
    ViewportPointerUp,
    RunPreset,
    TogglePause,
    TextChar(char),
    TextBackspace,
    TextEnter,
    TextEscape,
    TextCursorMove(isize),
    TextColMove(isize),
    TextHome,
    TextEnd,
    DevFindNext,
    DevJumpError,
    DevSaveFile,
    ToggleHeroAnim,
    CycleSunAngle,
    CycleBiome,
    QuickSaveSession,
    QuickLoadSession,
    PackagePortableGame,
    PenPressure {
        pressure: f32,
        tilt_x: i32,
        tilt_y: i32,
        is_pen: bool,
    },
    Click { x: i32, y: i32 },
    ViewportPointerDown {
        x: i32,
        y: i32,
        right_button: bool,
        shift: bool,
    },
    ViewportPointerDrag {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
        right_button: bool,
        shift: bool,
    },
    Close,
}

#[cfg(windows)]
mod imp {
    use super::{HostEvent, Placement};
    use crate::viewport::{StudioFramebuffer, studio_by_index};
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::marker::PhantomData;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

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
        fn GetKeyState(n_virt_key: i32) -> i16;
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
    }

    const WM_CLOSE: u32 = 0x0010;
    const WM_KEYDOWN: u32 = 0x0100;
    const WM_CHAR: u32 = 0x0102;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_RBUTTONDOWN: u32 = 0x0204;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_MOUSEWHEEL: u32 = 0x020A;
    const WM_POINTERUPDATE: u32 = 0x0245;
    const WM_POINTERDOWN: u32 = 0x0246;
    const WM_POINTERUP: u32 = 0x0247;
    const PT_PEN: u32 = 3;
    const PEN_MASK_PRESSURE: u32 = 0x0001;
    const PEN_MASK_TILT_X: u32 = 0x0004;
    const PEN_MASK_TILT_Y: u32 = 0x0008;

    const MK_LBUTTON: usize = 0x0001;
    const MK_RBUTTON: usize = 0x0002;
    const MK_SHIFT: usize = 0x0004;
    const PM_REMOVE: u32 = 1;
    const GWLP_USERDATA: i32 = -21;
    const SW_SHOWNORMAL: i32 = 1;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const SW_SHOWMINNOACTIVE: i32 = 7;

    const WS_OVERLAPPED: u32 = 0;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_SYSMENU: u32 = 0x0008_0000;
    const WS_MINIMIZEBOX: u32 = 0x0002_0000;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;

    const IDC_ARROW: usize = 32512;
    const ERROR_CLASS_ALREADY_EXISTS: i32 = 1410;
    const SRCCOPY: u32 = 0x00CC_0020;
    const OFFSCREEN_POSITION: i32 = -32000;
    const CW_USEDEFAULT: i32 = i32::MIN;

    const VK_BACK: usize = 0x08;
    const VK_RETURN: usize = 0x0D;
    const VK_ESCAPE: usize = 0x1B;
    const VK_SPACE: usize = 0x20;
    const VK_PRIOR: usize = 0x21;
    const VK_NEXT: usize = 0x22;
    const VK_END: usize = 0x23;
    const VK_HOME: usize = 0x24;
    const VK_LEFT: usize = 0x25;
    const VK_UP: usize = 0x26;
    const VK_RIGHT: usize = 0x27;
    const VK_DOWN: usize = 0x28;
    const VK_ADD: usize = 0x6B;
    const VK_SUBTRACT: usize = 0x6D;
    const VK_OEM_PLUS: usize = 0xBB;
    const VK_OEM_MINUS: usize = 0xBD;
    const VK_OEM_4: usize = 0xDB; // '['
    const VK_OEM_6: usize = 0xDD; // ']'

    struct WindowState {
        close_requested: AtomicBool,
        text_capture: AtomicBool,
        left_dragging: RefCell<bool>,
        right_dragging: RefCell<bool>,
        last_mouse: RefCell<(i32, i32)>,
        last_input_at: RefCell<Option<Instant>>,
        events: RefCell<Vec<HostEvent>>,
    }

    impl WindowState {
        fn new() -> Self {
            Self {
                close_requested: AtomicBool::new(false),
                text_capture: AtomicBool::new(false),
                left_dragging: RefCell::new(false),
                right_dragging: RefCell::new(false),
                last_mouse: RefCell::new((0, 0)),
                last_input_at: RefCell::new(None),
                events: RefCell::new(Vec::new()),
            }
        }

        fn mark_input_now(&self) {
            let mut slot = self.last_input_at.borrow_mut();
            if slot.is_none() {
                *slot = Some(Instant::now());
            }
        }

        fn push_event(&self, ev: HostEvent) {
            self.events.borrow_mut().push(ev);
        }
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
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState };
        if !ptr.is_null() {
            let state = unsafe { &*ptr };
            match msg {
                WM_CLOSE => {
                    state.close_requested.store(true, Ordering::SeqCst);
                    state.push_event(HostEvent::Close);
                    return 0;
                }
                WM_KEYDOWN => {
                    state.mark_input_now();
                    let ctrl_down = unsafe { GetKeyState(0x11) } < 0;
                    let shift_down = unsafe { GetKeyState(0x10) } < 0;
                    if state.text_capture.load(Ordering::Relaxed) {
                        match wparam {
                            VK_ESCAPE => state.push_event(HostEvent::TextEscape),
                            VK_BACK => state.push_event(HostEvent::TextBackspace),
                            VK_RETURN => state.push_event(HostEvent::TextEnter),
                            VK_UP => state.push_event(HostEvent::TextCursorMove(-1)),
                            VK_DOWN => state.push_event(HostEvent::TextCursorMove(1)),
                            VK_LEFT => state.push_event(HostEvent::TextColMove(-1)),
                            VK_RIGHT => state.push_event(HostEvent::TextColMove(1)),
                            VK_HOME => state.push_event(HostEvent::TextHome),
                            VK_END => state.push_event(HostEvent::TextEnd),
                            VK_PRIOR => state.push_event(HostEvent::TextCursorMove(-10)),
                            VK_NEXT => state.push_event(HostEvent::TextCursorMove(10)),
                            0x46 if ctrl_down => state.push_event(HostEvent::DevFindNext),
                            0x4A if ctrl_down => state.push_event(HostEvent::DevJumpError),
                            0x53 if ctrl_down => state.push_event(HostEvent::DevSaveFile),
                            0x59 if ctrl_down => state.push_event(HostEvent::Redo),
                            0x5A if ctrl_down => state.push_event(HostEvent::Undo),
                            _ => {}
                        }
                        return 0;
                    }
                    match wparam {
                        VK_ESCAPE => {
                            state.close_requested.store(true, Ordering::SeqCst);
                            state.push_event(HostEvent::Close);
                            return 0;
                        }
                        0x31..=0x39 => {
                            if let Some(studio) = studio_by_index(wparam - 0x31) {
                                state.push_event(HostEvent::SelectStudio(studio));
                            }
                            return 0;
                        }
                        0x41 => {
                            // 'A'
                            state.push_event(HostEvent::PlaytestMove {
                                forward: 0.0,
                                right: -1.0,
                            });
                            return 0;
                        }
                        0x42 => {
                            // 'B'
                            state.push_event(HostEvent::CyclePlacementTool);
                            return 0;
                        }
                        0x44 => {
                            // 'D'
                            state.push_event(HostEvent::PlaytestMove {
                                forward: 0.0,
                                right: 1.0,
                            });
                            return 0;
                        }
                        0x46 if ctrl_down => {
                            state.push_event(HostEvent::DevFindNext);
                            return 0;
                        }
                        0x47 => {
                            // 'G'
                            state.push_event(HostEvent::ToggleAdaptive);
                            return 0;
                        }
                        0x4A if ctrl_down => {
                            state.push_event(HostEvent::DevJumpError);
                            return 0;
                        }
                        0x4C if !ctrl_down => {
                            state.push_event(HostEvent::CycleSunAngle);
                            return 0;
                        }
                        0x4D if !ctrl_down => {
                            state.push_event(HostEvent::CycleBiome);
                            return 0;
                        }
                        0x4E if !ctrl_down => {
                            state.push_event(HostEvent::ToggleHeroAnim);
                            return 0;
                        }
                        0x4F if ctrl_down => {
                            // Ctrl+O
                            state.push_event(HostEvent::LoadLevel);
                            return 0;
                        }
                        0x50 => {
                            // 'P'
                            state.push_event(HostEvent::TogglePlaytest);
                            return 0;
                        }
                        0x52 => {
                            // 'R'
                            state.push_event(HostEvent::RunPreset);
                            return 0;
                        }
                        0x53 => {
                            // Ctrl+S saves level; plain 'S' toggles sculpt mode.
                            if ctrl_down {
                                state.push_event(HostEvent::SaveLevel);
                            } else {
                                state.push_event(HostEvent::ToggleSculptMode);
                            }
                            return 0;
                        }
                        0x55 => {
                            // 'U'
                            state.push_event(HostEvent::ToggleGpuVisBuffer);
                            return 0;
                        }
                        0x56 => {
                            // 'V'
                            state.push_event(HostEvent::CycleAdaptiveViz);
                            return 0;
                        }
                        0x57 => {
                            // 'W'
                            state.push_event(HostEvent::PlaytestMove {
                                forward: 1.0,
                                right: 0.0,
                            });
                            return 0;
                        }
                        0x58 => {
                            // 'X'
                            state.push_event(HostEvent::PlaytestMove {
                                forward: -1.0,
                                right: 0.0,
                            });
                            return 0;
                        }
                        0x59 if ctrl_down => {
                            // Ctrl+Y
                            state.push_event(HostEvent::Redo);
                            return 0;
                        }
                        0x5A if ctrl_down => {
                            // Ctrl+Z
                            state.push_event(HostEvent::Undo);
                            return 0;
                        }
                        0x2E | 0x08 => {
                            // Delete / Backspace
                            state.push_event(HostEvent::DeleteSelected);
                            return 0;
                        }
                        0x74 => {
                            // VK_F5
                            state.push_event(HostEvent::ExportAndPlayLevel);
                            return 0;
                        }
                        0x75 => {
                            // VK_F6
                            state.push_event(HostEvent::QuickSaveSession);
                            return 0;
                        }
                        0x76 => {
                            // VK_F7
                            state.push_event(HostEvent::QuickLoadSession);
                            return 0;
                        }
                        0x77 => {
                            // VK_F8
                            state.push_event(HostEvent::PackagePortableGame);
                            return 0;
                        }
                        VK_ADD | VK_OEM_PLUS => {
                            state.push_event(HostEvent::ZoomFactor(0.82));
                            return 0;
                        }
                        VK_SUBTRACT | VK_OEM_MINUS => {
                            state.push_event(HostEvent::ZoomFactor(1.22));
                            return 0;
                        }
                        VK_OEM_4 => {
                            if shift_down {
                                state.push_event(HostEvent::AdjustBrushStrength(-0.25));
                            } else {
                                state.push_event(HostEvent::AdjustBrushRadius(-0.75));
                            }
                            return 0;
                        }
                        VK_OEM_6 => {
                            if shift_down {
                                state.push_event(HostEvent::AdjustBrushStrength(0.25));
                            } else {
                                state.push_event(HostEvent::AdjustBrushRadius(0.75));
                            }
                            return 0;
                        }
                        VK_SPACE => {
                            state.push_event(HostEvent::TogglePause);
                            return 0;
                        }
                        VK_LEFT => {
                            state.push_event(HostEvent::OrbitDelta {
                                dyaw: -0.10,
                                dpitch: 0.0,
                            });
                            return 0;
                        }
                        VK_RIGHT => {
                            state.push_event(HostEvent::OrbitDelta {
                                dyaw: 0.10,
                                dpitch: 0.0,
                            });
                            return 0;
                        }
                        VK_UP => {
                            state.push_event(HostEvent::OrbitDelta {
                                dyaw: 0.0,
                                dpitch: -0.08,
                            });
                            return 0;
                        }
                        VK_DOWN => {
                            state.push_event(HostEvent::OrbitDelta {
                                dyaw: 0.0,
                                dpitch: 0.08,
                            });
                            return 0;
                        }
                        VK_PRIOR => {
                            state.push_event(HostEvent::TextCursorMove(-10));
                            return 0;
                        }
                        VK_NEXT => {
                            state.push_event(HostEvent::TextCursorMove(10));
                            return 0;
                        }
                        _ => {}
                    }
                }
                WM_CHAR => {
                    if state.text_capture.load(Ordering::Relaxed)
                        && (0x20..=0x7E).contains(&wparam)
                    {
                        state.push_event(HostEvent::TextChar(wparam as u8 as char));
                        return 0;
                    }
                }
                WM_POINTERDOWN | WM_POINTERUPDATE => {
                    state.mark_input_now();
                    let pointer_id = (wparam & 0xFFFF) as u32;
                    let mut ptype = 0u32;
                    if unsafe { GetPointerType(pointer_id, &mut ptype) } != 0 && ptype == PT_PEN {
                        let mut info = PointerPenInfo::default();
                        if unsafe { GetPointerPenInfo(pointer_id, &mut info) } != 0 {
                            let pressure = if (info.pen_mask & PEN_MASK_PRESSURE) != 0 {
                                (info.pressure as f32 / 1024.0).clamp(0.05, 1.0)
                            } else {
                                1.0
                            };
                            let tilt_x = if (info.pen_mask & PEN_MASK_TILT_X) != 0 {
                                info.tilt_x
                            } else {
                                0
                            };
                            let tilt_y = if (info.pen_mask & PEN_MASK_TILT_Y) != 0 {
                                info.tilt_y
                            } else {
                                0
                            };
                            state.push_event(HostEvent::PenPressure {
                                pressure,
                                tilt_x,
                                tilt_y,
                                is_pen: true,
                            });
                        }
                    }
                }
                WM_POINTERUP => {
                    state.push_event(HostEvent::PenPressure {
                        pressure: 1.0,
                        tilt_x: 0,
                        tilt_y: 0,
                        is_pen: false,
                    });
                }
                WM_LBUTTONDOWN => {
                    state.mark_input_now();
                    let (x, y) = decode_lparam_xy(lparam);
                    let shift = (wparam & MK_SHIFT) != 0;
                    *state.left_dragging.borrow_mut() = true;
                    *state.last_mouse.borrow_mut() = (x, y);
                    state.push_event(HostEvent::Click { x, y });
                    state.push_event(HostEvent::ViewportPointerDown {
                        x,
                        y,
                        right_button: false,
                        shift,
                    });
                    return 0;
                }
                WM_LBUTTONUP => {
                    *state.left_dragging.borrow_mut() = false;
                    state.push_event(HostEvent::ViewportPointerUp);
                    return 0;
                }
                WM_RBUTTONDOWN => {
                    let (x, y) = decode_lparam_xy(lparam);
                    let shift = (wparam & MK_SHIFT) != 0;
                    *state.right_dragging.borrow_mut() = true;
                    *state.last_mouse.borrow_mut() = (x, y);
                    state.push_event(HostEvent::ViewportPointerDown {
                        x,
                        y,
                        right_button: true,
                        shift,
                    });
                    return 0;
                }
                WM_RBUTTONUP => {
                    *state.right_dragging.borrow_mut() = false;
                    return 0;
                }
                WM_MOUSEWHEEL => {
                    let delta = ((wparam >> 16) as u16) as i16;
                    if delta != 0 {
                        let notches = delta as f32 / 120.0;
                        state.push_event(HostEvent::ZoomFactor(0.85_f32.powf(notches)));
                    }
                    return 0;
                }
                WM_MOUSEMOVE => {
                    let (x, y) = decode_lparam_xy(lparam);
                    let shift = (wparam & MK_SHIFT) != 0;
                    if (wparam & MK_LBUTTON) != 0 && *state.left_dragging.borrow() {
                        state.mark_input_now();
                        let (lx, ly) = *state.last_mouse.borrow();
                        let dx = x - lx;
                        let dy = y - ly;
                        *state.last_mouse.borrow_mut() = (x, y);
                        state.push_event(HostEvent::ViewportPointerDrag {
                            x,
                            y,
                            dx,
                            dy,
                            right_button: false,
                            shift,
                        });
                    } else if (wparam & MK_LBUTTON) == 0 {
                        *state.left_dragging.borrow_mut() = false;
                    }
                    if (wparam & MK_RBUTTON) != 0 && *state.right_dragging.borrow() {
                        let (lx, ly) = *state.last_mouse.borrow();
                        let dx = x - lx;
                        let dy = y - ly;
                        *state.last_mouse.borrow_mut() = (x, y);
                        state.push_event(HostEvent::ViewportPointerDrag {
                            x,
                            y,
                            dx,
                            dy,
                            right_button: true,
                            shift,
                        });
                    } else if (wparam & MK_RBUTTON) == 0 {
                        *state.right_dragging.borrow_mut() = false;
                    }
                    return 0;
                }
                _ => {}
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub struct Win32Window {
        hwnd: Hwnd,
        width: usize,
        height: usize,
        state: Box<WindowState>,
        last_present_latency_ms: Option<f32>,
        _not_send: PhantomData<*const ()>,
    }

    impl Win32Window {
        pub fn open(
            title: &str,
            width: usize,
            height: usize,
            placement: Placement,
        ) -> Result<Self, String> {
            if width == 0 || height == 0 || width > i32::MAX as usize || height > i32::MAX as usize
            {
                return Err(format!("window size {width}x{height} is invalid"));
            }
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let class_name = wide("BroadswordDesktopStudioWindow");
                let class = WndClassExW {
                    cb_size: std::mem::size_of::<WndClassExW>() as u32,
                    style: 0,
                    wnd_proc: Some(wnd_proc),
                    cls_extra: 0,
                    wnd_extra: 0,
                    instance,
                    icon: 0,
                    cursor: LoadCursorW(0, IDC_ARROW),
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
                    Placement::OffScreen => WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    Placement::Normal | Placement::Minimised => 0,
                };
                let mut rect = Rect {
                    left: 0,
                    top: 0,
                    right: width as i32,
                    bottom: height as i32,
                };
                AdjustWindowRectEx(&mut rect, style, 0, ex_style);

                let (x, y) = match placement {
                    Placement::OffScreen => (OFFSCREEN_POSITION, OFFSCREEN_POSITION),
                    Placement::Normal | Placement::Minimised => (CW_USEDEFAULT, CW_USEDEFAULT),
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
                    instance,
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
                        Placement::Normal => SW_SHOWNORMAL,
                        Placement::OffScreen => SW_SHOWNOACTIVATE,
                        Placement::Minimised => SW_SHOWMINNOACTIVE,
                    },
                );

                Ok(Self {
                    hwnd,
                    width,
                    height,
                    state,
                    last_present_latency_ms: None,
                    _not_send: PhantomData,
                })
            }
        }

        pub fn hwnd(&self) -> isize {
            self.hwnd
        }

        pub fn set_text_capture(&self, enabled: bool) {
            self.state.text_capture.store(enabled, Ordering::Relaxed);
        }

        pub fn pump(&mut self) -> Vec<HostEvent> {
            unsafe {
                let mut msg = Msg::default();
                while PeekMessageW(&mut msg, self.hwnd, 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let mut out: Vec<HostEvent> = self.state.events.borrow_mut().drain(..).collect();
            if self.state.close_requested.load(Ordering::SeqCst)
                && !out.iter().any(|e| matches!(e, HostEvent::Close))
            {
                out.push(HostEvent::Close);
            }
            out
        }

        pub fn is_open(&self) -> bool {
            !self.state.close_requested.load(Ordering::SeqCst)
        }

        pub fn present(&mut self, fb: &StudioFramebuffer) -> Result<(), String> {
            if fb.width() != self.width || fb.height() != self.height {
                return Err(format!(
                    "framebuffer is {}x{} but window is {}x{}",
                    fb.width(),
                    fb.height(),
                    self.width,
                    self.height
                ));
            }
            if unsafe { IsIconic(self.hwnd) } != 0 {
                return Ok(());
            }
            let info = BitmapInfo {
                header: BitmapInfoHeader {
                    size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    width: self.width as i32,
                    height: -(self.height as i32), // top-down DIB
                    planes: 1,
                    bit_count: 32,
                    compression: 0, // BI_RGB
                    size_image: 0,
                    x_pels: 0,
                    y_pels: 0,
                    clr_used: 0,
                    clr_important: 0,
                },
                colors: [0],
            };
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
                    fb.pixels().as_ptr() as *const c_void,
                    &info,
                    0, // DIB_RGB_COLORS
                    SRCCOPY,
                );
                ReleaseDC(self.hwnd, hdc);
                if lines == 0 {
                    return Err("StretchDIBits copied no scan lines".to_string());
                }
            }
            if let Some(t0) = self.state.last_input_at.borrow_mut().take() {
                self.last_present_latency_ms = Some(t0.elapsed().as_secs_f32() * 1000.0);
            }
            Ok(())
        }

        pub fn take_last_present_latency_ms(&mut self) -> Option<f32> {
            self.last_present_latency_ms.take()
        }
    }

    #[cfg(all(test, target_pointer_width = "64"))]
    mod tests {
        use super::{PointerInfo, PointerPenInfo};

        #[test]
        fn pointer_pen_info_matches_win64_abi_size() {
            assert_eq!(std::mem::size_of::<PointerInfo>(), 96);
            assert_eq!(std::mem::size_of::<PointerPenInfo>(), 120);
        }
    }

    impl Drop for Win32Window {
        fn drop(&mut self) {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
    }
}

#[cfg(windows)]
pub use imp::Win32Window;

#[cfg(not(windows))]
pub struct Win32Window;

#[cfg(not(windows))]
impl Win32Window {
    pub fn open(
        _title: &str,
        _width: usize,
        _height: usize,
        _placement: Placement,
    ) -> Result<Self, String> {
        Err("Win32Window requires Windows".to_string())
    }

    pub fn pump(&mut self) -> Vec<HostEvent> {
        vec![HostEvent::Close]
    }

    pub fn is_open(&self) -> bool {
        false
    }

    pub fn present(&mut self, _fb: &crate::viewport::StudioFramebuffer) -> Result<(), String> {
        Err("Win32Window requires Windows".to_string())
    }

    pub fn set_text_capture(&self, _enabled: bool) {}

    pub fn take_last_present_latency_ms(&mut self) -> Option<f32> {
        None
    }
}

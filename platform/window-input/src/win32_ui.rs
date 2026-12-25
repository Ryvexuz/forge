//! `UiWindow` on Win32. Needs Windows 10 version 1607 or newer.

use crate::desktop::{NativeWindowHandle, win32_pen_contact};
use crate::dib;
use crate::events::{EventKind, InputEvent, KeyModifiers, MouseButton, WindowId};
use crate::latency::{Clock, QpcClock};
use crate::pen::{PenPhase, PenSample, PenTimeSource};
use crate::ui_window::{CaretArea, ClipboardImage, Cursor, UiWindowOptions};
use crate::win32_mouse::{HeldMouse, Told};
use core::ffi::c_void;
use std::cell::{Cell, OnceCell, RefCell};
use std::marker::PhantomData;
use std::ptr::{null, null_mut};
use std::time::Duration;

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
#[derive(Clone, Copy, Default)]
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
#[derive(Clone, Copy, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct MinMaxInfo {
    reserved: Point,
    max_size: Point,
    max_position: Point,
    min_track: Point,
    max_track: Point,
}

#[repr(C)]
#[derive(Default)]
struct MonitorInfo {
    size: u32,
    monitor: Rect,
    work: Rect,
    flags: u32,
}

#[repr(C)]
struct TrackMouse {
    size: u32,
    flags: u32,
    window: Hwnd,
    hover_time: u32,
}

#[repr(C)]
struct CompositionForm {
    style: u32,
    position: Point,
    area: Rect,
}

#[repr(C)]
struct CandidateForm {
    index: u32,
    style: u32,
    position: Point,
    area: Rect,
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
    fn DestroyWindow(hwnd: Hwnd) -> i32;
    fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
    fn SetWindowTextW(hwnd: Hwnd, text: *const u16) -> i32;
    fn SetForegroundWindow(hwnd: Hwnd) -> i32;
    fn GetForegroundWindow() -> Hwnd;
    fn IsIconic(hwnd: Hwnd) -> i32;
    fn PeekMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn PostMessageW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn MsgWaitForMultipleObjectsEx(
        count: u32,
        handles: *const isize,
        milliseconds: u32,
        wake_mask: u32,
        flags: u32,
    ) -> u32;
    fn SetWindowLongPtrW(hwnd: Hwnd, index: i32, value: isize) -> isize;
    fn GetWindowLongPtrW(hwnd: Hwnd, index: i32) -> isize;
    fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
    fn ClientToScreen(hwnd: Hwnd, point: *mut Point) -> i32;
    fn SetWindowPos(hwnd: Hwnd, after: Hwnd, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
    fn AdjustWindowRectExForDpi(
        rect: *mut Rect,
        style: u32,
        menu: i32,
        ex_style: u32,
        dpi: u32,
    ) -> i32;
    fn GetDpiForWindow(hwnd: Hwnd) -> u32;
    fn GetDpiForSystem() -> u32;
    fn SetThreadDpiAwarenessContext(context: isize) -> isize;
    fn GetKeyState(vk: i32) -> i16;
    fn SetCapture(hwnd: Hwnd) -> Hwnd;
    fn ReleaseCapture() -> i32;
    fn TrackMouseEvent(track: *mut TrackMouse) -> i32;
    fn LoadCursorW(instance: isize, name: usize) -> isize;
    fn SetCursor(cursor: isize) -> isize;
    fn GetPointerType(pointer_id: u32, pointer_type: *mut u32) -> i32;
    fn OpenClipboard(hwnd: Hwnd) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(format: u32) -> isize;
    fn SetClipboardData(format: u32, memory: isize) -> isize;
    fn RegisterClipboardFormatW(name: *const u16) -> u32;
    fn GetDC(hwnd: Hwnd) -> isize;
    fn ReleaseDC(hwnd: Hwnd, hdc: isize) -> i32;
    fn SetTimer(hwnd: Hwnd, id: usize, milliseconds: u32, function: usize) -> usize;
    fn KillTimer(hwnd: Hwnd, id: usize) -> i32;
    fn MonitorFromRect(rect: *const Rect, flags: u32) -> isize;
    fn MonitorFromWindow(hwnd: Hwnd, flags: u32) -> isize;
    fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
    fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
    fn ScreenToClient(hwnd: Hwnd, point: *mut Point) -> i32;
}

#[allow(clashing_extern_declarations)]
#[link(name = "gdi32")]
unsafe extern "system" {
    fn SetDIBitsToDevice(
        hdc: isize,
        x_dest: i32,
        y_dest: i32,
        width: u32,
        height: u32,
        x_src: i32,
        y_src: i32,
        start_scan: u32,
        scan_lines: u32,
        bits: *const c_void,
        info: *const BitmapInfoHeader,
        usage: u32,
    ) -> i32;
}

#[allow(clashing_extern_declarations)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> isize;
    fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
    fn GlobalFree(memory: isize) -> isize;
    fn GlobalLock(memory: isize) -> *mut c_void;
    fn GlobalUnlock(memory: isize) -> i32;
    fn GlobalSize(memory: isize) -> usize;
    fn ConvertThreadToFiberEx(parameter: *mut c_void, flags: u32) -> *mut c_void;
    fn CreateFiberEx(
        commit: usize,
        reserve: usize,
        flags: u32,
        start: unsafe extern "system" fn(*mut c_void),
        parameter: *mut c_void,
    ) -> *mut c_void;
    fn SwitchToFiber(fiber: *mut c_void);
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn OleInitialize(reserved: *mut c_void) -> i32;
    fn OleUninitialize();
    fn RegisterDragDrop(hwnd: Hwnd, target: *mut c_void) -> i32;
    fn RevokeDragDrop(hwnd: Hwnd) -> i32;
    fn ReleaseStgMedium(medium: *mut StorageMedium);
}

#[link(name = "imm32")]
unsafe extern "system" {
    fn ImmGetContext(hwnd: Hwnd) -> isize;
    fn ImmReleaseContext(hwnd: Hwnd, context: isize) -> i32;
    fn ImmAssociateContextEx(hwnd: Hwnd, context: isize, flags: u32) -> i32;
    fn ImmGetCompositionStringW(context: isize, index: u32, buffer: *mut c_void, bytes: u32)
    -> i32;
    fn ImmSetCompositionWindow(context: isize, form: *const CompositionForm) -> i32;
    fn ImmSetCandidateWindow(context: isize, form: *const CandidateForm) -> i32;
    fn ImmNotifyIME(context: isize, action: u32, index: u32, value: u32) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn DragAcceptFiles(hwnd: Hwnd, accept: i32);
    fn DragQueryFileW(drop: isize, index: u32, file: *mut u16, length: u32) -> u32;
    fn DragQueryPoint(drop: isize, point: *mut Point) -> i32;
    fn DragFinish(drop: isize);
}

const WM_NULL: u32 = 0x0000;
const WM_SIZE: u32 = 0x0005;
const WM_SETFOCUS: u32 = 0x0007;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_CLOSE: u32 = 0x0010;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_SETCURSOR: u32 = 0x0020;
const WM_GETMINMAXINFO: u32 = 0x0024;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_SYSCHAR: u32 = 0x0106;
const WM_IME_STARTCOMPOSITION: u32 = 0x010D;
const WM_IME_ENDCOMPOSITION: u32 = 0x010E;
const WM_IME_COMPOSITION: u32 = 0x010F;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MBUTTONUP: u32 = 0x0208;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_XBUTTONDOWN: u32 = 0x020B;
const WM_XBUTTONUP: u32 = 0x020C;
const WM_MOUSEHWHEEL: u32 = 0x020E;
const WM_CAPTURECHANGED: u32 = 0x0215;
const WM_TIMER: u32 = 0x0113;
const WM_ENTERMENULOOP: u32 = 0x0211;
const WM_EXITMENULOOP: u32 = 0x0212;
const WM_ENTERSIZEMOVE: u32 = 0x0231;
const WM_EXITSIZEMOVE: u32 = 0x0232;
const WM_DROPFILES: u32 = 0x0233;
const WM_POINTERUPDATE: u32 = 0x0245;
const WM_POINTERDOWN: u32 = 0x0246;
const WM_POINTERUP: u32 = 0x0247;
const WM_IME_SETCONTEXT: u32 = 0x0281;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_DPICHANGED: u32 = 0x02E0;

const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const CW_USEDEFAULT: i32 = i32::MIN;
const WS_POPUP: u32 = 0x8000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_EX_TOPMOST: u32 = 0x0008;
const GWLP_USERDATA: i32 = -21;
const GWLP_OWNER: i32 = -8;
const GWL_STYLE: i32 = -16;
const GWL_EXSTYLE: i32 = -20;
const HWND_TOP: Hwnd = 0;
const HWND_TOPMOST: Hwnd = -1;
const HWND_NOTOPMOST: Hwnd = -2;
const MONITOR_DEFAULTTONEAREST: u32 = 2;
const FIBER_FLAG_FLOAT_SWITCH: u32 = 1;
/// Fires while Windows keeps control in a loop of its own.
const LOOP_TIMER: usize = 1;
const SIZE_MINIMIZED: usize = 1;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_FRAMECHANGED: u32 = 0x0020;
const SW_SHOWNORMAL: i32 = 1;
const SW_RESTORE: i32 = 9;
const PM_REMOVE: u32 = 1;
const QS_ALLINPUT: u32 = 0x04FF;
const MWMO_INPUTAVAILABLE: u32 = 4;
const TME_LEAVE: u32 = 2;
const HTCLIENT: u32 = 1;
const PT_PEN: u32 = 3;
const PER_MONITOR_AWARE_V2: isize = -4;
const ERROR_CLASS_ALREADY_EXISTS: i32 = 1410;

const VK_SHIFT: i32 = 0x10;
const VK_CONTROL: i32 = 0x11;
const VK_MENU: i32 = 0x12;
const VK_LWIN: i32 = 0x5B;
const VK_RWIN: i32 = 0x5C;
const VK_LCONTROL: i32 = 0xA2;
const VK_RCONTROL: i32 = 0xA3;
const VK_RMENU: i32 = 0xA5;
/// The input method has taken this key.
const VK_PROCESSKEY: usize = 0xE5;
const VK_F4: usize = 0x73;
const VK_SPACE: usize = 0x20;
const MK_CONTROL: usize = 0x0008;

const GCS_COMPSTR: u32 = 0x0008;
const GCS_COMPATTR: u32 = 0x0010;
const GCS_CURSORPOS: u32 = 0x0080;
const GCS_RESULTSTR: u32 = 0x0800;
const ISC_SHOWUICOMPOSITIONWINDOW: isize = 0x8000_0000;
const IACE_DEFAULT: u32 = 0x0010;
const CFS_POINT: u32 = 0x0002;
const CFS_EXCLUDE: u32 = 0x0080;
const NI_COMPOSITIONSTR: u32 = 0x0015;
const CPS_CANCEL: u32 = 0x0004;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_DIBV5: u32 = 17;
const GMEM_MOVEABLE: u32 = 0x0002;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16()
        .filter(|&unit| unit != 0)
        .chain(std::iter::once(0))
        .collect()
}

/// Windows answers questions about sizes in the units of the asking thread.
/// While this lives, those are real pixels.
struct RealPixels(isize);

impl RealPixels {
    fn new() -> Self {
        // SAFETY: a documented constant; no pointers.
        Self(unsafe { SetThreadDpiAwarenessContext(PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for RealPixels {
    fn drop(&mut self) {
        // SAFETY: puts back what `new` was given.
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

/// Windows does not return from a message while a person moves or resizes a
/// window or has its menu open. The interface would stand still. So messages are
/// handled on a second stack, a fiber: when such a loop has news, it is left
/// waiting there and `pump` returns with the events. The next `pump` goes on
/// where the loop was.
#[derive(Clone, Copy)]
struct Fibers {
    main: *mut c_void,
    messages: *mut c_void,
}

thread_local! {
    /// `None` inside if the system gave no fiber; the loops then block.
    static FIBERS: OnceCell<Option<Fibers>> = const { OnceCell::new() };
    static ON_MESSAGE_FIBER: Cell<bool> = const { Cell::new(false) };
    /// How many of Windows' own loops are running.
    static LOOPS: Cell<u32> = const { Cell::new(0) };
}

fn fibers() -> Option<Fibers> {
    FIBERS.with(|fibers| {
        *fibers.get_or_init(|| {
            // SAFETY: this thread becomes a fiber once and stays one. The second
            // fiber runs `message_fiber`, which never returns, for as long as
            // the thread lives.
            unsafe {
                let main = ConvertThreadToFiberEx(null_mut(), FIBER_FLAG_FLOAT_SWITCH);
                if main.is_null() {
                    return None;
                }
                let messages =
                    CreateFiberEx(0, 0, FIBER_FLAG_FLOAT_SWITCH, message_fiber, null_mut());
                (!messages.is_null()).then_some(Fibers { main, messages })
            }
        })
    })
}

/// Handles the messages that are there.
fn handle_messages() {
    if ON_MESSAGE_FIBER.get() {
        return; // a handler asked for more; the loop below goes on by itself
    }
    match fibers() {
        Some(fibers) => {
            ON_MESSAGE_FIBER.set(true);
            // SAFETY: the fiber is live, and it is not the running one.
            unsafe { SwitchToFiber(fibers.messages) };
        }
        None => drain_messages(),
    }
}

/// Goes back to `pump`, if one of Windows' loops is what runs now.
fn give_way() {
    if ON_MESSAGE_FIBER.get()
        && LOOPS.get() > 0
        && let Some(fibers) = fibers()
    {
        ON_MESSAGE_FIBER.set(false);
        // SAFETY: the main fiber waits in `handle_messages`.
        unsafe { SwitchToFiber(fibers.main) };
    }
}

unsafe extern "system" fn message_fiber(_: *mut c_void) {
    loop {
        drain_messages();
        ON_MESSAGE_FIBER.set(false);
        if let Some(fibers) = fibers() {
            // SAFETY: the main fiber waits in `handle_messages`.
            unsafe { SwitchToFiber(fibers.main) };
        }
    }
}

fn drain_messages() {
    let mut msg = Msg::default();
    // SAFETY: handles this thread's messages on this thread.
    unsafe {
        while PeekMessageW(&mut msg, 0, 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

struct State {
    clock: QpcClock,
    events: RefCell<Vec<(u64, EventKind)>>,
    modifiers: Cell<KeyModifiers>,
    /// First half of a character outside the basic plane.
    surrogate: Cell<Option<u16>>,
    caret: Cell<Option<CaretArea>>,
    cursor: Cell<isize>,
    watching_leave: Cell<bool>,
    mouse: HeldMouse,
    /// Which buttons are held, by our button numbers.
    buttons: Cell<u32>,
    pointer: Cell<(i32, i32)>,
    pen_at: Cell<(i32, i32)>,
    min_size: (u32, u32),
    /// Files over the window, while they are.
    hovered: RefCell<Vec<String>>,
}

impl State {
    fn push(&self, kind: EventKind) {
        self.events.borrow_mut().push((self.clock.now_us(), kind));
    }

    fn sync_modifiers(&self) {
        // SAFETY: reads the key state that belongs to the current message.
        let held = |vk| unsafe { GetKeyState(vk) } < 0;
        // AltGr arrives as right Alt with a made-up left Ctrl. It is for
        // typing, so it must not look like a shortcut.
        let alt_gr = held(VK_RMENU) && held(VK_LCONTROL) && !held(VK_RCONTROL);
        self.set_modifiers(KeyModifiers {
            shift: held(VK_SHIFT),
            ctrl: held(VK_CONTROL) && !alt_gr,
            alt: held(VK_MENU) && !alt_gr,
            system: held(VK_LWIN) || held(VK_RWIN),
        });
    }

    fn set_modifiers(&self, modifiers: KeyModifiers) {
        if self.modifiers.replace(modifiers) != modifiers {
            self.push(EventKind::Modifiers(modifiers));
        }
    }

    fn button(&self, hwnd: Hwnd, number: u8, down: bool, (x, y): (i32, i32)) {
        self.sync_modifiers();
        let bit = 1 << number;
        let before = self.buttons.get();
        let after = if down { before | bit } else { before & !bit };
        self.buttons.set(after);
        // SAFETY: plain calls for this thread's own window. The capture keeps a
        // drag alive outside the window.
        unsafe {
            if before == 0 && after != 0 {
                SetCapture(hwnd);
            } else if before != 0 && after == 0 {
                ReleaseCapture();
            }
        }
        self.push_button(number, down, (x, y));
    }

    fn push_button(&self, number: u8, down: bool, (x, y): (i32, i32)) {
        let button = match number {
            1 => MouseButton::Left,
            2 => MouseButton::Middle,
            3 => MouseButton::Right,
            button => return self.push(EventKind::ExtraButton { button, down, x, y }),
        };
        self.push(EventKind::MouseButton { button, down, x, y });
    }

    fn char_unit(&self, unit: u16) {
        let text = match (self.surrogate.take(), unit) {
            (_, 0xD800..=0xDBFF) => {
                self.surrogate.set(Some(unit));
                return;
            }
            (Some(high), 0xDC00..=0xDFFF) => String::from_utf16_lossy(&[high, unit]),
            _ => String::from_utf16_lossy(&[unit]),
        };
        if !text.chars().any(char::is_control) {
            self.push(EventKind::Text(text));
        }
    }

    fn composition(&self, hwnd: Hwnd, changed: u32) {
        // SAFETY: the context is released below, and every buffer is ours.
        unsafe {
            let context = ImmGetContext(hwnd);
            if context == 0 {
                return;
            }
            if changed & GCS_RESULTSTR != 0 {
                let text = String::from_utf16_lossy(&composition_text(context, GCS_RESULTSTR));
                if !text.is_empty() {
                    self.push(EventKind::Text(text));
                }
            }
            if changed & GCS_COMPSTR != 0 {
                let units = composition_text(context, GCS_COMPSTR);
                let marks = composition_bytes(context, GCS_COMPATTR);
                let cursor = ImmGetCompositionStringW(context, GCS_CURSORPOS, null_mut(), 0);
                self.push(EventKind::Composition {
                    text: String::from_utf16_lossy(&units),
                    selection: composition_selection(&units, &marks, cursor),
                });
            }
            ImmReleaseContext(hwnd, context);
        }
        self.place_candidates(hwnd);
    }

    /// Puts the list of candidates next to the caret without covering it.
    fn place_candidates(&self, hwnd: Hwnd) {
        let Some(caret) = self.caret.get() else {
            return;
        };
        let area = Rect {
            left: caret.x,
            top: caret.y,
            right: caret.x + caret.width,
            bottom: caret.y + caret.height,
        };
        let position = Point {
            x: caret.x,
            y: caret.y,
        };
        // SAFETY: the context is released, and Windows copies both forms.
        unsafe {
            let context = ImmGetContext(hwnd);
            if context == 0 {
                return;
            }
            ImmSetCompositionWindow(
                context,
                &CompositionForm {
                    style: CFS_POINT,
                    position,
                    area,
                },
            );
            ImmSetCandidateWindow(
                context,
                &CandidateForm {
                    index: 0,
                    style: CFS_EXCLUDE,
                    position,
                    area,
                },
            );
            ImmReleaseContext(hwnd, context);
        }
    }

    fn pen(&self, hwnd: Hwnd, msg: u32, id: u32) {
        let mut kind = 0;
        // SAFETY: `kind` is writable.
        if unsafe { GetPointerType(id, &mut kind) } == 0 || kind != PT_PEN {
            return;
        }
        let blank = PenSample {
            id,
            phase: PenPhase::Up,
            x: self.pen_at.get().0,
            y: self.pen_at.get().1,
            pressure: 0.0,
            tilt_x: 0,
            tilt_y: 0,
            rotation: 0,
            t0_us: self.clock.now_us(),
            source: PenTimeSource::DispatchQpc,
        };
        let sample = if msg == WM_POINTERUP {
            blank
        } else if let Some(sample) = win32_pen_contact(hwnd, &self.clock, msg, blank) {
            sample
        } else {
            return; // only hovering
        };
        self.pen_at.set((sample.x, sample.y));
        self.push(EventKind::Pen {
            x: sample.x,
            y: sample.y,
            pressure: sample.pressure,
            tilt_x: sample.tilt_x,
            tilt_y: sample.tilt_y,
            rotation: sample.rotation,
        });
    }

    fn files(&self, drop: isize) {
        let mut at = Point::default();
        // SAFETY: `drop` comes from WM_DROPFILES and is finished once.
        let names = unsafe {
            DragQueryPoint(drop, &mut at);
            let names = file_names(drop);
            DragFinish(drop);
            names
        };
        self.dropped(names, at);
    }

    fn dropped(&self, names: Vec<String>, at: Point) {
        for path in names {
            self.push(EventKind::FileDrop {
                path,
                x: at.x,
                y: at.y,
            });
        }
        self.push(EventKind::FileLeave);
    }
}

/// # Safety
/// `drop` is a live list of files, in the form the shell passes them.
unsafe fn file_names(drop: isize) -> Vec<String> {
    // SAFETY: asks for each length first and then passes a buffer of that size.
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
        (0..count)
            .map(|index| {
                let length = DragQueryFileW(drop, index, null_mut(), 0);
                let mut name = vec![0; length as usize + 1];
                let copied = DragQueryFileW(drop, index, name.as_mut_ptr(), length + 1);
                String::from_utf16_lossy(&name[..copied as usize])
            })
            .collect()
    }
}

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

impl Guid {
    fn is(&self, first: u32) -> bool {
        // Both interfaces here end like all of OLE's own.
        self.0 == first && self.1 == 0 && self.2 == 0 && self.3 == [0xC0, 0, 0, 0, 0, 0, 0, 0x46]
    }
}

const IUNKNOWN: u32 = 0;
const IDROPTARGET: u32 = 0x122;

#[repr(C)]
struct FormatRequest {
    format: u16,
    device: *const c_void,
    aspect: u32,
    index: i32,
    medium: u32,
}

#[repr(C)]
struct StorageMedium {
    kind: u32,
    /// The member of the union for memory.
    memory: isize,
    release: *mut c_void,
}

/// The start of `IDataObject`: only `GetData` is used.
#[repr(C)]
struct DataObject {
    table: *const DataObjectTable,
}

#[repr(C)]
struct DataObjectTable {
    unknown: [usize; 3],
    get_data:
        unsafe extern "system" fn(*mut DataObject, *const FormatRequest, *mut StorageMedium) -> i32,
}

const CF_HDROP: u16 = 15;
const DVASPECT_CONTENT: u32 = 1;
const TYMED_HGLOBAL: u32 = 1;
const DROPEFFECT_NONE: u32 = 0;
const DROPEFFECT_COPY: u32 = 1;
const S_OK: i32 = 0;
const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;

/// Tells the shell about files over the window. Belongs to one window, which
/// takes it back before it goes, so the count of references is not needed.
#[repr(C)]
struct DropTarget {
    table: *const DropTargetTable,
    hwnd: Hwnd,
    state: *const State,
}

#[repr(C)]
struct DropTargetTable {
    query: unsafe extern "system" fn(*mut DropTarget, *const Guid, *mut *mut c_void) -> i32,
    add: unsafe extern "system" fn(*mut DropTarget) -> u32,
    release: unsafe extern "system" fn(*mut DropTarget) -> u32,
    enter: unsafe extern "system" fn(*mut DropTarget, *mut DataObject, u32, Point, *mut u32) -> i32,
    over: unsafe extern "system" fn(*mut DropTarget, u32, Point, *mut u32) -> i32,
    leave: unsafe extern "system" fn(*mut DropTarget) -> i32,
    drop: unsafe extern "system" fn(*mut DropTarget, *mut DataObject, u32, Point, *mut u32) -> i32,
}

static DROP_TARGET: DropTargetTable = DropTargetTable {
    query: target_query,
    add: target_count,
    release: target_count,
    enter: target_enter,
    over: target_over,
    leave: target_leave,
    drop: target_drop,
};

unsafe extern "system" fn target_query(
    this: *mut DropTarget,
    wanted: *const Guid,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: COM passes a valid id and a writable pointer.
    unsafe {
        if (*wanted).is(IUNKNOWN) || (*wanted).is(IDROPTARGET) {
            *out = this.cast();
            S_OK
        } else {
            *out = null_mut();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn target_count(_: *mut DropTarget) -> u32 {
    1
}

/// # Safety
/// `data` is the live object of a drag.
unsafe fn dragged_files(data: *mut DataObject) -> Vec<String> {
    let request = FormatRequest {
        format: CF_HDROP,
        device: null(),
        aspect: DVASPECT_CONTENT,
        index: -1,
        medium: TYMED_HGLOBAL,
    };
    let mut medium = StorageMedium {
        kind: 0,
        memory: 0,
        release: null_mut(),
    };
    // SAFETY: the object fills in the medium, which is released once.
    unsafe {
        if data.is_null() || ((*(*data).table).get_data)(data, &request, &mut medium) != S_OK {
            return Vec::new(); // text or something else
        }
        let names = if medium.kind == TYMED_HGLOBAL {
            file_names(medium.memory)
        } else {
            Vec::new()
        };
        ReleaseStgMedium(&mut medium);
        names
    }
}

impl DropTarget {
    fn inside(&self, mut at: Point) -> Point {
        // SAFETY: a live window and a writable point.
        unsafe {
            ScreenToClient(self.hwnd, &mut at);
        }
        at
    }

    fn hover(&self, at: Point) -> u32 {
        // SAFETY: the state outlives the registration of this target.
        let state = unsafe { &*self.state };
        if state.hovered.borrow().is_empty() {
            return DROPEFFECT_NONE;
        }
        let at = self.inside(at);
        state.push(EventKind::FileHover { x: at.x, y: at.y });
        DROPEFFECT_COPY
    }
}

unsafe extern "system" fn target_enter(
    this: *mut DropTarget,
    data: *mut DataObject,
    _: u32,
    at: Point,
    effect: *mut u32,
) -> i32 {
    // SAFETY: COM passes our own target, a live object and a writable effect.
    unsafe {
        let names = dragged_files(data);
        *(*(*this).state).hovered.borrow_mut() = names;
        *effect = (*this).hover(at);
    }
    S_OK
}

unsafe extern "system" fn target_over(
    this: *mut DropTarget,
    _: u32,
    at: Point,
    effect: *mut u32,
) -> i32 {
    // SAFETY: as in `target_enter`.
    unsafe {
        *effect = (*this).hover(at);
    }
    S_OK
}

unsafe extern "system" fn target_leave(this: *mut DropTarget) -> i32 {
    // SAFETY: as in `target_enter`.
    let state = unsafe { &*(*this).state };
    if !state.hovered.take().is_empty() {
        state.push(EventKind::FileLeave);
    }
    S_OK
}

unsafe extern "system" fn target_drop(
    this: *mut DropTarget,
    data: *mut DataObject,
    _: u32,
    at: Point,
    effect: *mut u32,
) -> i32 {
    // SAFETY: as in `target_enter`.
    unsafe {
        let names = dragged_files(data);
        let state = &*(*this).state;
        state.hovered.take();
        *effect = if names.is_empty() {
            DROPEFFECT_NONE
        } else {
            DROPEFFECT_COPY
        };
        if !names.is_empty() {
            state.dropped(names, (*this).inside(at));
        }
    }
    S_OK
}

/// # Safety
/// `context` is a live input context.
unsafe fn composition_bytes(context: isize, index: u32) -> Vec<u8> {
    // SAFETY: asks for the size first and then passes a buffer of that size.
    unsafe {
        let length = ImmGetCompositionStringW(context, index, null_mut(), 0).max(0);
        let mut bytes = vec![0u8; length as usize];
        let copied =
            ImmGetCompositionStringW(context, index, bytes.as_mut_ptr().cast(), length as u32);
        bytes.truncate(copied.max(0) as usize);
        bytes
    }
}

/// # Safety
/// `context` is a live input context.
unsafe fn composition_text(context: isize, index: u32) -> Vec<u16> {
    // SAFETY: passed on.
    unsafe { composition_bytes(context, index) }
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect()
}

/// The clause being converted, or the caret, as a start and length in
/// characters. Windows counts in UTF-16 units.
fn composition_selection(units: &[u16], marks: &[u8], cursor: i32) -> Option<(u32, u32)> {
    let characters = |range: &[u16]| char::decode_utf16(range.iter().copied()).count() as u32;
    // 1 and 3 mark the clause the person is choosing for.
    let target = |mark: &u8| matches!(mark, 1 | 3);
    if let Some(start) = marks.iter().position(target) {
        let end = marks.iter().rposition(target)? + 1;
        let clause = units.get(start..end)?;
        return Some((characters(&units[..start]), characters(clause)));
    }
    let cursor = usize::try_from(cursor).ok()?;
    Some((characters(units.get(..cursor)?), 0))
}

fn low(value: isize) -> i32 {
    i32::from(value as u16 as i16)
}

fn high(value: isize) -> i32 {
    i32::from((value >> 16) as u16 as i16)
}

unsafe extern "system" fn wnd_proc(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: reads our own pointer from the window it was stored in.
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State };
    if state.is_null() {
        // SAFETY: passes on the arguments.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: `UiWindow` owns the state and clears the pointer before it goes.
    // Handlers never keep a borrow of `events` across a call into Windows,
    // which can call back here.
    let state = unsafe { &*state };
    match state.mouse.message(hwnd, msg, wparam, lparam) {
        Some(Told::Moved(dx, dy)) => state.push(EventKind::MouseMotion { dx, dy }),
        Some(Told::Answer(answer)) => return answer,
        None => {}
    }
    let at = if state.mouse.is_held() {
        // The hidden pointer wanders about, but for the interface it stays.
        state.pointer.get()
    } else {
        (low(lparam), high(lparam))
    };
    match msg {
        WM_CLOSE => {
            state.push(EventKind::Close);
            return 0;
        }
        WM_ERASEBKGND => return 1, // every frame covers the whole window
        WM_SETFOCUS => {
            state.push(EventKind::Focus { gained: true });
            state.sync_modifiers();
            return 0;
        }
        WM_KILLFOCUS => {
            state.push(EventKind::Focus { gained: false });
            state.set_modifiers(KeyModifiers::default());
            return 0;
        }
        WM_SIZE => {
            if wparam != SIZE_MINIMIZED {
                state.push(EventKind::Resize {
                    width: u32::from(lparam as u16),
                    height: u32::from((lparam >> 16) as u16),
                });
                // The new size is drawn before the frame around it moves on.
                give_way();
            }
            return 0;
        }
        WM_ENTERSIZEMOVE | WM_ENTERMENULOOP => {
            LOOPS.set(LOOPS.get() + 1);
            // SAFETY: a timer of this thread's window, without a callback.
            unsafe {
                SetTimer(hwnd, LOOP_TIMER, 10, 0);
            }
            return 0;
        }
        WM_EXITSIZEMOVE | WM_EXITMENULOOP => {
            LOOPS.set(LOOPS.get().saturating_sub(1));
            // SAFETY: stops the timer from above.
            unsafe {
                KillTimer(hwnd, LOOP_TIMER);
            }
            return 0;
        }
        WM_TIMER if wparam == LOOP_TIMER => {
            give_way();
            return 0;
        }
        WM_DPICHANGED => {
            state.push(EventKind::Scale {
                factor: (wparam & 0xFFFF) as f32 / 96.0,
            });
            // SAFETY: Windows passes the size it suggests as a rectangle.
            unsafe {
                let rect = *(lparam as *const Rect);
                SetWindowPos(
                    hwnd,
                    0,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            return 0;
        }
        WM_GETMINMAXINFO => {
            // SAFETY: Windows passes a writable MINMAXINFO.
            unsafe {
                let dpi = GetDpiForWindow(hwnd).max(1);
                let (w, h) = outer_size(state.min_size, dpi);
                (*(lparam as *mut MinMaxInfo)).min_track = Point { x: w, y: h };
            }
            return 0;
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            state.sync_modifiers();
            if wparam != VK_PROCESSKEY {
                state.push(EventKind::Key {
                    code: wparam as u32,
                    down: matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN),
                });
            }
            // Alt+F4 and Alt+Space stay with Windows. Other Alt keys would
            // open a menu we do not have.
            if !(matches!(msg, WM_SYSKEYDOWN) && matches!(wparam, VK_F4 | VK_SPACE)) {
                return 0;
            }
        }
        WM_SYSCHAR if wparam != VK_SPACE => return 0,
        WM_CHAR => {
            state.char_unit(wparam as u16);
            return 0;
        }
        WM_IME_SETCONTEXT => {
            // The text field shows the composition itself.
            // SAFETY: passes on the arguments, with one flag less.
            return unsafe {
                DefWindowProcW(hwnd, msg, wparam, lparam & !ISC_SHOWUICOMPOSITIONWINDOW)
            };
        }
        WM_IME_STARTCOMPOSITION => {
            state.place_candidates(hwnd);
            return 0;
        }
        WM_IME_COMPOSITION => {
            state.composition(hwnd, lparam as u32);
            return 0;
        }
        WM_IME_ENDCOMPOSITION => {
            state.push(EventKind::Composition {
                text: String::new(),
                selection: None,
            });
            return 0;
        }
        WM_MOUSEMOVE => {
            if !state.watching_leave.replace(true) {
                let mut track = TrackMouse {
                    size: size_of::<TrackMouse>() as u32,
                    flags: TME_LEAVE,
                    window: hwnd,
                    hover_time: 0,
                };
                // SAFETY: a filled-in structure for this thread's window.
                unsafe {
                    TrackMouseEvent(&mut track);
                }
            }
            state.pointer.set(at);
            state.push(EventKind::MouseMove { x: at.0, y: at.1 });
            return 0;
        }
        WM_MOUSELEAVE => {
            state.watching_leave.set(false);
            state.push(EventKind::PointerLeft);
            return 0;
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP => {
            state.button(hwnd, 1, msg == WM_LBUTTONDOWN, at);
            return 0;
        }
        WM_MBUTTONDOWN | WM_MBUTTONUP => {
            state.button(hwnd, 2, msg == WM_MBUTTONDOWN, at);
            return 0;
        }
        WM_RBUTTONDOWN | WM_RBUTTONUP => {
            state.button(hwnd, 3, msg == WM_RBUTTONDOWN, at);
            return 0;
        }
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let number = if wparam >> 16 & 0xFFFF == 1 { 4 } else { 5 };
            state.button(hwnd, number, msg == WM_XBUTTONDOWN, at);
            return 1;
        }
        WM_CAPTURECHANGED => {
            // Something else took the mouse. The releases will not come.
            let held = state.buttons.replace(0);
            for number in 1..=5 {
                if held & 1 << number != 0 {
                    state.push_button(number, false, state.pointer.get());
                }
            }
            return 0;
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let notches = high(wparam as isize) as f32 / 120.0;
            let kind = if msg == WM_MOUSEWHEEL {
                EventKind::Wheel { x: 0.0, y: notches }
            } else {
                EventKind::Wheel { x: notches, y: 0.0 }
            };
            state.sync_modifiers();
            let held = state.modifiers.get();
            // Trackpads report a pinch as the wheel with a Ctrl nobody pressed.
            if wparam & MK_CONTROL != 0 {
                state.set_modifiers(KeyModifiers { ctrl: true, ..held });
            }
            state.push(kind);
            state.set_modifiers(held);
            return 0;
        }
        WM_SETCURSOR if lparam as u32 & 0xFFFF == HTCLIENT => {
            // SAFETY: a shared system cursor or none.
            unsafe {
                SetCursor(state.cursor.get());
            }
            return 1;
        }
        WM_DROPFILES => {
            state.files(wparam as isize);
            return 0;
        }
        // Windows turns the pen into mouse messages after this, which moves the
        // pointer like a mouse does.
        WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP => {
            state.pen(hwnd, msg, (wparam & 0xFFFF) as u32);
        }
        _ => {}
    }
    // SAFETY: passes on the arguments.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Size of a window whose content has this size in points.
fn outer_size(points: (u32, u32), dpi: u32) -> (i32, i32) {
    let pixels = |points: u32| (points as f32 * dpi as f32 / 96.0).round() as i32;
    let mut rect = Rect {
        right: pixels(points.0),
        bottom: pixels(points.1),
        ..Default::default()
    };
    // SAFETY: a writable rectangle.
    unsafe {
        AdjustWindowRectExForDpi(&mut rect, WS_OVERLAPPEDWINDOW, 0, 0, dpi);
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

/// # Safety
/// `monitor` comes from Windows.
unsafe fn monitor_info(monitor: isize) -> Option<MonitorInfo> {
    let mut info = MonitorInfo {
        size: size_of::<MonitorInfo>() as u32,
        ..MonitorInfo::default()
    };
    // SAFETY: a writable structure that says its size.
    (unsafe { GetMonitorInfoW(monitor, &mut info) } != 0).then_some(info)
}

/// Asks the shell to tell about files over the window. If another part of the
/// program set this thread up in a way OLE can not use, files still arrive when
/// they are let go.
///
/// # Safety
/// The window is live, and the state lives until `RevokeDragDrop`.
unsafe fn accept_files(hwnd: Hwnd, state: &State) -> *mut DropTarget {
    // SAFETY: the target lives until the window takes it back in `drop`.
    unsafe {
        if OleInitialize(null_mut()) >= 0 {
            let target = Box::into_raw(Box::new(DropTarget {
                table: &DROP_TARGET,
                hwnd,
                state,
            }));
            if RegisterDragDrop(hwnd, target.cast()) == S_OK {
                return target;
            }
            drop(Box::from_raw(target));
            OleUninitialize();
        }
        DragAcceptFiles(hwnd, 1);
        null_mut()
    }
}

/// Ends another window's [`UiWindow::wait`] from any thread.
#[derive(Clone)]
pub struct Waker(Hwnd);

impl Waker {
    pub fn wake(&self) {
        // SAFETY: posting is allowed from any thread. If the window is gone the
        // call fails, which is fine.
        unsafe {
            PostMessageW(self.0, WM_NULL, 0, 0);
        }
    }
}

/// What a window looked like before it covered the screen.
#[derive(Clone, Copy)]
struct Before {
    style: isize,
    place: Rect,
}

pub struct UiWindow {
    hwnd: Hwnd,
    instance: isize,
    state: Box<State>,
    /// Null if the shell only tells about files that were let go.
    drop_target: *mut DropTarget,
    before_full_screen: Cell<Option<Before>>,
    _not_send: PhantomData<*const ()>,
}

impl UiWindow {
    pub fn open(title: &str, options: UiWindowOptions) -> Result<Self, String> {
        let (width, height) = options.size;
        let limit = 1..=16_384;
        if !limit.contains(&width) || !limit.contains(&height) {
            return Err(format!("window size {width}x{height} is invalid"));
        }
        let _pixels = RealPixels::new();
        let class_name = wide("BroadswordInterfaceWindow");
        let title = wide(title);
        // SAFETY: all strings and structures live through the calls, and the
        // state outlives the window that points to it.
        unsafe {
            let instance = GetModuleHandleW(null());
            let arrow = LoadCursorW(0, cursor_name(Cursor::Arrow));
            let class = WndClassExW {
                cb_size: size_of::<WndClassExW>() as u32,
                style: 0,
                wnd_proc: Some(wnd_proc),
                cls_extra: 0,
                wnd_extra: 0,
                instance,
                icon: 0,
                cursor: arrow,
                background: 0,
                menu_name: null(),
                class_name: class_name.as_ptr(),
                icon_sm: 0,
            };
            if RegisterClassExW(&class) == 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS) {
                    return Err(format!("RegisterClassExW failed: {error}"));
                }
            }
            let guess = GetDpiForSystem().max(1);
            let (w, h) = outer_size(options.size, guess);
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                w,
                h,
                0,
                0,
                instance,
                null_mut(),
            );
            if hwnd == 0 {
                return Err(format!(
                    "CreateWindowExW failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let state = Box::new(State {
                clock: QpcClock::new(),
                events: RefCell::default(),
                modifiers: Cell::default(),
                surrogate: Cell::new(None),
                caret: Cell::new(None),
                cursor: Cell::new(arrow),
                watching_leave: Cell::new(false),
                mouse: HeldMouse::default(),
                buttons: Cell::new(0),
                pointer: Cell::new((0, 0)),
                pen_at: Cell::new((0, 0)),
                min_size: options.min_size,
                hovered: RefCell::default(),
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &raw const *state as isize);
            // No input method until a text field has the keyboard.
            ImmAssociateContextEx(hwnd, 0, 0);
            let drop_target = accept_files(hwnd, &state);
            let this = Self {
                hwnd,
                instance,
                state,
                drop_target,
                before_full_screen: Cell::new(None),
                _not_send: PhantomData,
            };
            // It may have opened on a screen with another scale.
            if GetDpiForWindow(hwnd) != guess {
                this.set_size(options.size);
            }
            if let Some((x, y)) = options.position {
                this.set_position(x, y);
            }
            if options.visible {
                this.show();
            }
            Ok(this)
        }
    }

    pub fn id(&self) -> WindowId {
        WindowId(self.hwnd as u64)
    }

    pub fn native_handle(&self) -> NativeWindowHandle {
        NativeWindowHandle::Win32 {
            hwnd: self.hwnd,
            hinstance: self.instance,
        }
    }

    pub fn waker(&self) -> Waker {
        Waker(self.hwnd)
    }

    /// Microseconds since the window opened, on the clock events use.
    pub fn now_us(&self) -> u64 {
        self.state.clock.now_us()
    }

    /// Everything that happened to this window since the last call.
    pub fn pump(&mut self) -> Vec<InputEvent> {
        handle_messages();
        let now = self.state.clock.now_us();
        self.state
            .events
            .take()
            .into_iter()
            .map(|(time, kind)| InputEvent {
                window: self.id(),
                t0_us: time.min(now),
                t1_us: now,
                kind,
            })
            .collect()
    }

    /// Sleeps until something happens to any window, a [`Waker`] is used or
    /// the time is up.
    pub fn wait(&self, timeout: Duration) {
        if !self.state.events.borrow().is_empty() {
            return;
        }
        let ms = timeout.as_micros().div_ceil(1000).min(0x7FFF_FFFF) as u32;
        // SAFETY: waits on no handles, only on this thread's messages.
        unsafe {
            MsgWaitForMultipleObjectsEx(0, null(), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }

    /// Size in physical pixels.
    pub fn size(&self) -> (u32, u32) {
        let _pixels = RealPixels::new();
        let mut rect = Rect::default();
        // SAFETY: a live window and a writable rectangle.
        unsafe {
            GetClientRect(self.hwnd, &mut rect);
        }
        (rect.right.max(0) as u32, rect.bottom.max(0) as u32)
    }

    /// 1.5 on a screen set to 150%.
    pub fn scale(&self) -> f32 {
        // SAFETY: a live window.
        unsafe { GetDpiForWindow(self.hwnd) }.max(1) as f32 / 96.0
    }

    /// The content's corner in screen coordinates.
    pub fn position(&self) -> Option<(i32, i32)> {
        let _pixels = RealPixels::new();
        let mut point = Point::default();
        // SAFETY: a live window and a writable point.
        (unsafe { ClientToScreen(self.hwnd, &mut point) } != 0).then_some((point.x, point.y))
    }

    /// Moves the content's corner there, or as near as keeps the title bar
    /// within reach: a saved place can be on a screen that is gone.
    pub fn set_position(&self, x: i32, y: i32) {
        let _pixels = RealPixels::new();
        let (width, height) = self.size();
        let size = (width as i32, height as i32);
        let area = Rect {
            left: x,
            top: y,
            right: x + size.0,
            bottom: y + size.1,
        };
        // SAFETY: a live window of this thread and writable outputs.
        unsafe {
            let monitor = MonitorFromRect(&area, MONITOR_DEFAULTTONEAREST);
            let (mut x, mut y) = (x, y);
            if let Some(info) = monitor_info(monitor) {
                let work = info.work;
                let screen = (
                    work.left,
                    work.top,
                    work.right - work.left,
                    work.bottom - work.top,
                );
                (x, y) = crate::ui_window::within_reach((x, y), size, screen);
            }
            // Windows moves the outer corner.
            let (mut outer, mut inner) = (Rect::default(), Point::default());
            GetWindowRect(self.hwnd, &mut outer);
            ClientToScreen(self.hwnd, &mut inner);
            let (x, y) = (x - (inner.x - outer.left), y - (inner.y - outer.top));
            let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(self.hwnd, 0, x, y, 0, 0, flags);
        }
    }

    pub fn set_size(&self, points: (u32, u32)) {
        let _pixels = RealPixels::new();
        // SAFETY: a live window of this thread.
        unsafe {
            let (w, h) = outer_size(points, GetDpiForWindow(self.hwnd).max(1));
            let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(self.hwnd, 0, 0, 0, w, h, flags);
        }
    }

    pub fn has_focus(&self) -> bool {
        // SAFETY: no pointers.
        unsafe { GetForegroundWindow() == self.hwnd }
    }

    pub fn is_minimised(&self) -> bool {
        // SAFETY: a live window.
        unsafe { IsIconic(self.hwnd) != 0 }
    }

    /// Whether nobody can see it. Windows does not tell without a swapchain.
    pub fn is_covered(&self) -> bool {
        false
    }

    /// Keeps this window above `owner` and minimises it together with it. Drop
    /// it before the owner.
    pub fn set_owner(&self, owner: &UiWindow) {
        // SAFETY: two live windows of this thread.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_OWNER, owner.hwnd);
        }
    }

    /// Covers the whole screen the window is on, or goes back to the size
    /// before.
    pub fn set_full_screen(&self, on: bool) {
        if on == self.is_full_screen() {
            return;
        }
        let _pixels = RealPixels::new();
        // SAFETY: a live window of this thread and writable outputs.
        unsafe {
            if on {
                let mut place = Rect::default();
                GetWindowRect(self.hwnd, &mut place);
                let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let Some(info) = monitor_info(monitor) else {
                    return;
                };
                let style = GetWindowLongPtrW(self.hwnd, GWL_STYLE);
                self.before_full_screen.set(Some(Before { style, place }));
                let plain = style & !(WS_OVERLAPPEDWINDOW as isize) | WS_POPUP as isize;
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, plain);
                let area = info.monitor;
                SetWindowPos(
                    self.hwnd,
                    HWND_TOP,
                    area.left,
                    area.top,
                    area.right - area.left,
                    area.bottom - area.top,
                    SWP_FRAMECHANGED,
                );
            } else if let Some(Before { style, place }) = self.before_full_screen.take() {
                // It can have been shown or hidden meanwhile.
                let visible = GetWindowLongPtrW(self.hwnd, GWL_STYLE) & WS_VISIBLE as isize;
                let style = style & !(WS_VISIBLE as isize) | visible;
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, style);
                SetWindowPos(
                    self.hwnd,
                    0,
                    place.left,
                    place.top,
                    place.right - place.left,
                    place.bottom - place.top,
                    SWP_FRAMECHANGED | SWP_NOZORDER,
                );
            }
        }
    }

    pub fn is_full_screen(&self) -> bool {
        self.before_full_screen.get().is_some()
    }

    /// Keeps the window above those of other programs.
    pub fn set_always_on_top(&self, on: bool) -> Result<(), String> {
        let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        // SAFETY: a live window of this thread.
        if unsafe { SetWindowPos(self.hwnd, after, 0, 0, 0, 0, flags) } != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().to_string())
        }
    }

    pub fn is_always_on_top(&self) -> bool {
        // SAFETY: a live window.
        unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST as isize != 0 }
    }

    /// Windows has no selection that is shared between programs.
    pub fn selected_text(&self) -> Option<String> {
        None
    }

    pub fn set_selected_text(&self, _: &str) {}

    /// Files over the window, while they are.
    pub fn hovered_files(&self) -> Vec<String> {
        self.state.hovered.borrow().clone()
    }

    pub fn set_title(&self, title: &str) {
        let title = wide(title);
        // SAFETY: a live window and a terminated string, which Windows copies.
        unsafe {
            SetWindowTextW(self.hwnd, title.as_ptr());
        }
    }

    pub fn show(&self) {
        // SAFETY: a live window of this thread.
        unsafe {
            ShowWindow(self.hwnd, SW_SHOWNORMAL);
        }
    }

    pub fn focus(&self) {
        // SAFETY: a live window of this thread.
        unsafe {
            if IsIconic(self.hwnd) != 0 {
                ShowWindow(self.hwnd, SW_RESTORE);
            }
            SetForegroundWindow(self.hwnd);
        }
    }

    /// Sets the pointer's shape over this window.
    pub fn set_cursor(&mut self, cursor: Cursor) {
        // SAFETY: loads a shared system cursor by its number.
        unsafe {
            let handle = if cursor == Cursor::Hidden {
                0
            } else {
                LoadCursorW(0, cursor_name(cursor))
            };
            if self.state.cursor.replace(handle) != handle && !self.state.mouse.is_held() {
                SetCursor(handle);
            }
        }
    }

    /// Hides the mouse, keeps it in the window and reports it as [`EventKind::MouseMotion`], or
    /// gives it back. Other windows are never disturbed: without the focus it is free.
    pub fn hold_mouse(&self, held: bool) {
        self.state.mouse.hold(self.hwnd, held);
        if !held {
            // SAFETY: a shared system cursor or none.
            unsafe { SetCursor(self.state.cursor.get()) };
        }
    }

    /// Says where text is being typed, or that no text field has the keyboard.
    /// The input method is on only while a caret is given.
    pub fn set_text_area(&mut self, caret: Option<CaretArea>) {
        let before = self.state.caret.replace(caret);
        if before == caret {
            return;
        }
        if before.is_some() != caret.is_some() {
            let flags = if caret.is_some() { IACE_DEFAULT } else { 0 };
            // SAFETY: a live window of this thread; 0 means no context.
            unsafe {
                ImmAssociateContextEx(self.hwnd, 0, flags);
            }
        }
        self.state.place_candidates(self.hwnd);
    }

    /// Drops text the input method has not finished.
    pub fn cancel_composition(&self) {
        // SAFETY: the context is released again.
        unsafe {
            let context = ImmGetContext(self.hwnd);
            if context != 0 {
                ImmNotifyIME(context, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
                ImmReleaseContext(self.hwnd, context);
            }
        }
    }

    pub fn clipboard_text(&self) -> Option<String> {
        let clipboard = OpenedClipboard::new(self.hwnd)?;
        let bytes = clipboard.read(CF_UNICODETEXT)?;
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .take_while(|&unit| unit != 0)
            .collect();
        Some(String::from_utf16_lossy(&units)).filter(|text| !text.is_empty())
    }

    pub fn set_clipboard_text(&self, text: &str) -> Result<(), String> {
        // Older Windows programs show one long line without the returns.
        let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
        let bytes: Vec<u8> = wide(&text).into_iter().flat_map(u16::to_le_bytes).collect();
        let clipboard = OpenedClipboard::new(self.hwnd).ok_or("the clipboard is in use")?;
        clipboard.replace(&[(CF_UNICODETEXT, &bytes)])
    }

    pub fn clipboard_image(&self) -> Option<ClipboardImage> {
        let clipboard = OpenedClipboard::new(self.hwnd)?;
        if let Some(png) = clipboard.read(png_format()) {
            return Some(ClipboardImage::Png(png));
        }
        // Windows makes each of these from the other.
        let bytes = clipboard
            .read(CF_DIBV5)
            .or_else(|| clipboard.read(CF_DIB))?;
        let (width, height, pixels) = dib::to_rgba(&bytes)?;
        Some(ClipboardImage::Rgba {
            width,
            height,
            pixels,
        })
    }

    /// Offers a picture to other programs, as a PNG file and as a bitmap.
    pub fn set_clipboard_image(
        &self,
        png: Vec<u8>,
        width: usize,
        height: usize,
        rgba: &[u8],
    ) -> Result<(), String> {
        let bitmap = dib::from_rgba(width, height, rgba).ok_or("the picture is damaged")?;
        let clipboard = OpenedClipboard::new(self.hwnd).ok_or("the clipboard is in use")?;
        clipboard.replace(&[(png_format(), &png), (CF_DIBV5, &bitmap)])
    }

    /// Shows a finished picture without a graphics card. Not usable once the
    /// window has a GPU surface.
    pub fn present_bgra(&self, bgra: &[u8], width: usize, height: usize) -> Result<(), String> {
        if Some(bgra.len()) != width.checked_mul(height).and_then(|n| n.checked_mul(4)) {
            return Err(format!(
                "framebuffer is {} bytes, not {width}x{height} pixels",
                bgra.len()
            ));
        }
        if self.is_minimised() || bgra.is_empty() {
            return Ok(());
        }
        let header = BitmapInfoHeader {
            size: size_of::<BitmapInfoHeader>() as u32,
            width: width as i32,
            height: -(height as i32),
            planes: 1,
            bit_count: 32,
            compression: 0,
            size_image: 0,
            x_pels: 0,
            y_pels: 0,
            clr_used: 0,
            clr_important: 0,
        };
        let _pixels = RealPixels::new();
        // SAFETY: the pixels match the header, and the context is released.
        unsafe {
            let context = GetDC(self.hwnd);
            if context == 0 {
                return Err("GetDC failed".to_string());
            }
            let lines = SetDIBitsToDevice(
                context,
                0,
                0,
                width as u32,
                height as u32,
                0,
                0,
                0,
                height as u32,
                bgra.as_ptr().cast(),
                &header,
                0,
            );
            ReleaseDC(self.hwnd, context);
            if lines == 0 {
                return Err("SetDIBitsToDevice copied nothing".to_string());
            }
        }
        Ok(())
    }
}

/// The clipboard, open until this is dropped.
struct OpenedClipboard;

impl OpenedClipboard {
    /// Another program may be using it for a moment, so this tries for 50 ms.
    fn new(hwnd: Hwnd) -> Option<Self> {
        for attempt in 0..10 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            // SAFETY: a live window of this thread.
            if unsafe { OpenClipboard(hwnd) } != 0 {
                return Some(Self);
            }
        }
        None
    }

    fn read(&self, format: u32) -> Option<Vec<u8>> {
        // SAFETY: the clipboard is open, so the memory stays valid while it is
        // locked. It belongs to the clipboard and is not freed here.
        unsafe {
            let memory = GetClipboardData(format);
            if memory == 0 {
                return None;
            }
            let data = GlobalLock(memory);
            if data.is_null() {
                return None;
            }
            let bytes = core::slice::from_raw_parts(data.cast::<u8>(), GlobalSize(memory)).to_vec();
            GlobalUnlock(memory);
            Some(bytes)
        }
    }

    fn replace(&self, items: &[(u32, &[u8])]) -> Result<(), String> {
        // SAFETY: the clipboard is open. It owns the memory once a call to
        // SetClipboardData succeeds; before that it is ours to free.
        unsafe {
            if EmptyClipboard() == 0 {
                return Err("EmptyClipboard failed".to_string());
            }
            for &(format, bytes) in items {
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
                if memory == 0 {
                    return Err("not enough memory for the clipboard".to_string());
                }
                let data = GlobalLock(memory);
                if data.is_null() {
                    GlobalFree(memory);
                    return Err("GlobalLock failed".to_string());
                }
                data.cast::<u8>()
                    .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
                GlobalUnlock(memory);
                if SetClipboardData(format, memory) == 0 {
                    GlobalFree(memory);
                    return Err("SetClipboardData failed".to_string());
                }
            }
        }
        Ok(())
    }
}

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        // SAFETY: opened by `new` on this thread.
        unsafe {
            CloseClipboard();
        }
    }
}

/// The format browsers and image editors use for PNG files.
fn png_format() -> u32 {
    let name = wide("PNG");
    // SAFETY: a terminated string. Registering twice gives the same number.
    unsafe { RegisterClipboardFormatW(name.as_ptr()) }
}

/// `IDC_*` numbers.
fn cursor_name(cursor: Cursor) -> usize {
    match cursor {
        Cursor::Arrow | Cursor::Hidden => 32512,
        Cursor::Text => 32513,
        Cursor::Wait => 32514,
        Cursor::Crosshair => 32515,
        Cursor::ResizeNwSe => 32642,
        Cursor::ResizeNeSw => 32643,
        Cursor::ResizeHorizontal => 32644,
        Cursor::ResizeVertical => 32645,
        Cursor::Move => 32646,
        Cursor::NotAllowed => 32648,
        Cursor::Hand => 32649,
        Cursor::Progress => 32650,
    }
}

impl Drop for UiWindow {
    fn drop(&mut self) {
        // SAFETY: takes the state away before the window sends its last
        // messages, and destroys the window and its drop target once.
        unsafe {
            if !self.drop_target.is_null() {
                RevokeDragDrop(self.hwnd);
                drop(Box::from_raw(self.drop_target));
                OleUninitialize();
            }
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
        }
    }
}

/// These need a real Windows desktop. They open hidden windows.
#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> UiWindow {
        let mut window = UiWindow::open(
            "Interface",
            UiWindowOptions {
                size: (640, 400),
                visible: false,
                ..Default::default()
            },
        )
        .unwrap();
        window.pump();
        window
    }

    fn send(window: &UiWindow, msg: u32, wparam: usize, lparam: isize) {
        // SAFETY: the messages used here carry numbers only.
        assert_ne!(unsafe { PostMessageW(window.hwnd, msg, wparam, lparam) }, 0);
    }

    fn kinds(window: &mut UiWindow) -> Vec<EventKind> {
        window.pump().into_iter().map(|event| event.kind).collect()
    }

    #[test]
    fn sizes_are_in_real_pixels() {
        let window = open();
        let scale = window.scale();
        assert_eq!(
            window.size(),
            (
                (640.0 * scale).round() as u32,
                (400.0 * scale).round() as u32
            )
        );
    }

    #[test]
    fn characters_outside_the_basic_plane_arrive_whole() {
        let mut window = open();
        for unit in "é日🚀\u{8}".encode_utf16() {
            send(&window, WM_CHAR, usize::from(unit), 0);
        }
        assert_eq!(
            kinds(&mut window),
            ["é", "日", "🚀"].map(|text| EventKind::Text(text.to_string()))
        );
    }

    #[test]
    fn wheel_and_side_buttons() {
        let mut window = open();
        send(&window, WM_MOUSEWHEEL, (-60i16 as u16 as usize) << 16, 0);
        send(&window, WM_MOUSEHWHEEL, 120 << 16, 0);
        send(&window, WM_XBUTTONDOWN, 1 << 16, 5 | 7 << 16);
        send(&window, WM_XBUTTONUP, 1 << 16, 5 | 7 << 16);
        let button = |down| EventKind::ExtraButton {
            button: 4,
            down,
            x: 5,
            y: 7,
        };
        assert_eq!(
            kinds(&mut window),
            [
                EventKind::Wheel { x: 0.0, y: -0.5 },
                EventKind::Wheel { x: 1.0, y: 0.0 },
                button(true),
                button(false),
            ]
        );
    }

    #[test]
    fn clipboard_text_and_pictures_come_back_as_they_went_in() {
        let window = open();
        window.set_clipboard_text("größe\n長さ").unwrap();
        assert_eq!(window.clipboard_text().as_deref(), Some("größe\r\n長さ"));
        let png = b"\x89PNG not a whole file".to_vec();
        window
            .set_clipboard_image(png.clone(), 1, 1, &[1, 2, 3, 255])
            .unwrap();
        let Some(ClipboardImage::Png(read)) = window.clipboard_image() else {
            panic!("no picture");
        };
        // Windows may round the size of the block up.
        assert!(read.starts_with(&png));
    }

    #[test]
    fn the_clause_being_converted_is_counted_in_characters() {
        let units: Vec<u16> = "a🚀日本".encode_utf16().collect();
        assert_eq!(
            composition_selection(&units, &[0, 0, 0, 1, 1], 5),
            Some((2, 2))
        );
        assert_eq!(composition_selection(&units, &[], 3), Some((2, 0)));
        assert_eq!(composition_selection(&units, &[], 9), None);
        assert_eq!(composition_selection(&units, &[], -1), None);
    }
}

//! Hand-declared Win32 window, input dispatch, and `StretchDIBits` software present for `shell_live`.

use crate::paint::Framebuffer;
use crate::protocol::PanelInputMsg;
use core::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Win32Error {
    Unsupported,
    OsError(String),
}

impl fmt::Display for Win32Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(f, "Win32 desktop windowing unsupported on this OS"),
            Self::OsError(msg) => write!(f, "Win32 error: {msg}"),
        }
    }
}

impl std::error::Error for Win32Error {}

#[cfg(windows)]
mod imp {
    use super::*;
    use core::ffi::c_void;
    use std::cell::RefCell;

    type Hwnd = isize;
    type Hdc = isize;
    type Hinstance = isize;
    type Wparam = usize;
    type Lparam = isize;
    type Lresult = isize;

    const CS_OWNDC: u32 = 0x0020;
    const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    const CW_USEDEFAULT: i32 = -2147483648;
    const PM_REMOVE: u32 = 0x0001;
    const GWLP_USERDATA: i32 = -21;
    const DIB_RGB_COLORS: u32 = 0;
    const SRCCOPY: u32 = 0x00CC_0020;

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
    const WM_MOUSEWHEEL: u32 = 0x020A;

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

    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [u32; 1],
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
        fn SetWindowLongPtrW(hWnd: Hwnd, nIndex: i32, dwNewLong: isize) -> isize;
        fn GetWindowLongPtrW(hWnd: Hwnd, nIndex: i32) -> isize;
        fn GetDC(hWnd: Hwnd) -> Hdc;
        fn ReleaseDC(hWnd: Hwnd, hDC: Hdc) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn StretchDIBits(
            hdc: Hdc,
            xDest: i32,
            yDest: i32,
            DestWidth: i32,
            DestHeight: i32,
            xSrc: i32,
            ySrc: i32,
            SrcWidth: i32,
            SrcHeight: i32,
            lpBits: *const c_void,
            lpbmi: *const BitmapInfo,
            iUsage: u32,
            rop: u32,
        ) -> i32;
    }

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(uPeriod: u32) -> u32;
        fn timeEndPeriod(uPeriod: u32) -> u32;
    }

    struct WindowState {
        events: Vec<PanelInputMsg>,
        close_requested: bool,
        width: i32,
        height: i32,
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
        // SAFETY: `GWLP_USERDATA` holds either 0 or a valid pointer to `RefCell<WindowState>`
        // boxed on `ShellWindow` and cleared before `DestroyWindow`.
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowState>;
        if !ptr.is_null() {
            // SAFETY: Single-threaded Win32 message pump owns the `WindowState` pointer.
            let cell = unsafe { &*ptr };
            if let Ok(mut st) = cell.try_borrow_mut() {
                match msg {
                    WM_MOUSEMOVE => {
                        st.events.push(PanelInputMsg::MouseMove {
                            x: signed_lo(l_param),
                            y: signed_hi(l_param),
                        });
                        return 0;
                    }
                    WM_LBUTTONDOWN | WM_LBUTTONUP => {
                        st.events.push(PanelInputMsg::MouseButton {
                            button: 0,
                            down: msg == WM_LBUTTONDOWN,
                            x: signed_lo(l_param),
                            y: signed_hi(l_param),
                        });
                        return 0;
                    }
                    WM_RBUTTONDOWN | WM_RBUTTONUP => {
                        st.events.push(PanelInputMsg::MouseButton {
                            button: 1,
                            down: msg == WM_RBUTTONDOWN,
                            x: signed_lo(l_param),
                            y: signed_hi(l_param),
                        });
                        return 0;
                    }
                    WM_MBUTTONDOWN | WM_MBUTTONUP => {
                        st.events.push(PanelInputMsg::MouseButton {
                            button: 2,
                            down: msg == WM_MBUTTONDOWN,
                            x: signed_lo(l_param),
                            y: signed_hi(l_param),
                        });
                        return 0;
                    }
                    WM_MOUSEWHEEL => {
                        let delta = ((w_param >> 16) & 0xFFFF) as i16 as i32;
                        st.events.push(PanelInputMsg::Wheel {
                            delta_x: 0,
                            delta_y: delta,
                            x: signed_lo(l_param),
                            y: signed_hi(l_param),
                        });
                        return 0;
                    }
                    WM_KEYDOWN | WM_KEYUP => {
                        st.events.push(PanelInputMsg::Key {
                            code: w_param as u32,
                            down: msg == WM_KEYDOWN,
                            modifiers: 0,
                        });
                        return 0;
                    }
                    WM_SIZE => {
                        let w = ((l_param & 0xFFFF) as i32).max(1);
                        let h = (((l_param >> 16) & 0xFFFF) as i32).max(1);
                        st.width = w;
                        st.height = h;
                        st.events.push(PanelInputMsg::Resize { w, h });
                        return 0;
                    }
                    WM_CLOSE => {
                        st.close_requested = true;
                        return 0;
                    }
                    WM_DESTROY => {
                        st.close_requested = true;
                        return 0;
                    }
                    _ => {}
                }
            }
        }
        // SAFETY: Fallback to default Win32 window procedure for unhandled messages.
        unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) }
    }

    pub struct ShellWindow {
        hwnd: Hwnd,
        state: Box<RefCell<WindowState>>,
        bgra_scratch: Vec<u8>,
        timer_period_set: bool,
    }

    impl ShellWindow {
        pub fn open(title: &str, width: i32, height: i32) -> Result<Self, Win32Error> {
            harden_process_dll_search();
            // SAFETY: Null module handle queries the current process HINSTANCE.
            let hinstance = unsafe { GetModuleHandleW(core::ptr::null()) };
            let class_str = format!("BroadswordShellWindow_{}", std::process::id());
            let class_name = to_wide(&class_str);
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
            // SAFETY: `wc` is a valid initialized `WndClassExW` with static `wnd_proc`.
            let atom = unsafe { RegisterClassExW(&wc) };
            if atom == 0 {
                // SAFETY: Reads thread-local last error.
                let err = unsafe { GetLastError() };
                if err != 1410 {
                    return Err(Win32Error::OsError(format!("RegisterClassExW failed ({err})")));
                }
            }

            let title_w = to_wide(title);
            // SAFETY: Valid class name, title, and process `hinstance`.
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    title_w.as_ptr(),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    width,
                    height,
                    0,
                    0,
                    hinstance,
                    core::ptr::null(),
                )
            };
            if hwnd == 0 {
                // SAFETY: Reads thread-local last error.
                let err = unsafe { GetLastError() };
                return Err(Win32Error::OsError(format!("CreateWindowExW failed ({err})")));
            }

            let state = Box::new(RefCell::new(WindowState {
                events: Vec::new(),
                close_requested: false,
                width,
                height,
            }));
            let state_ptr = (&*state as *const RefCell<WindowState>) as isize;
            // SAFETY: `hwnd` is a newly created window and `state` stays boxed for the window's life.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr);
                timeBeginPeriod(1);
            }

            Ok(Self {
                hwnd,
                state,
                bgra_scratch: Vec::new(),
                timer_period_set: true,
            })
        }

        pub fn pump_events(&mut self) -> Vec<PanelInputMsg> {
            let mut msg = Msg::default();
            // SAFETY: `msg` is stack-allocated and `PeekMessageW` processes messages on this thread.
            while unsafe { PeekMessageW(&mut msg, 0, 0, 0, PM_REMOVE) } != 0 {
                // SAFETY: `msg` was populated by `PeekMessageW`.
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let mut st = self.state.borrow_mut();
            core::mem::take(&mut st.events)
        }

        pub fn close_requested(&self) -> bool {
            self.state.borrow().close_requested
        }

        pub fn size(&self) -> (i32, i32) {
            let st = self.state.borrow();
            (st.width, st.height)
        }

        pub fn present(&mut self, fb: &Framebuffer) -> Result<(), Win32Error> {
            if fb.width == 0 || fb.height == 0 {
                return Ok(());
            }
            self.bgra_scratch.resize(fb.pixels.len(), 0);
            for (dst, src) in self
                .bgra_scratch
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(fb.pixels.as_chunks::<4>().0.iter())
            {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = src[3];
            }

            let bmi = BitmapInfo {
                bmi_header: BitmapInfoHeader {
                    bi_size: core::mem::size_of::<BitmapInfoHeader>() as u32,
                    bi_width: fb.width as i32,
                    bi_height: -(fb.height as i32),
                    bi_planes: 1,
                    bi_bit_count: 32,
                    bi_compression: 0,
                    bi_size_image: self.bgra_scratch.len() as u32,
                    bi_x_pels_per_meter: 0,
                    bi_y_pels_per_meter: 0,
                    bi_clr_used: 0,
                    bi_clr_important: 0,
                },
                bmi_colors: [0],
            };
            // SAFETY: `self.hwnd` is an open window; `GetDC` and `ReleaseDC` are paired;
            // `bgra_scratch` contains `width * height * 4` bytes matching `bmi`.
            unsafe {
                let hdc = GetDC(self.hwnd);
                if hdc == 0 {
                    return Err(Win32Error::OsError("GetDC returned null".into()));
                }
                StretchDIBits(
                    hdc,
                    0,
                    0,
                    fb.width as i32,
                    fb.height as i32,
                    0,
                    0,
                    fb.width as i32,
                    fb.height as i32,
                    self.bgra_scratch.as_ptr() as *const c_void,
                    &bmi as *const BitmapInfo,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                ReleaseDC(self.hwnd, hdc);
            }
            Ok(())
        }
    }

    impl Drop for ShellWindow {
        fn drop(&mut self) {
            // SAFETY: Clear `GWLP_USERDATA` before destroying the window so `wnd_proc` never
            // dereferences `self.state` after drop, and balance `timeBeginPeriod(1)`.
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
                if self.timer_period_set {
                    timeEndPeriod(1);
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub struct ShellWindow;

    impl ShellWindow {
        pub fn open(_title: &str, _width: i32, _height: i32) -> Result<Self, Win32Error> {
            Err(Win32Error::Unsupported)
        }
        pub fn pump_events(&mut self) -> Vec<PanelInputMsg> {
            Vec::new()
        }
        pub fn close_requested(&self) -> bool {
            true
        }
        pub fn size(&self) -> (i32, i32) {
            (0, 0)
        }
        pub fn present(&mut self, _fb: &Framebuffer) -> Result<(), Win32Error> {
            Err(Win32Error::Unsupported)
        }
    }
}

pub use imp::ShellWindow;

//! Zero-dependency Win32 FFI desktop window (`user32` + `gdi32` + `kernel32`) for `broadsword-game`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Visible interactive window (default when launched directly).
    Normal,
    /// Off-screen without activation (`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`) for headless/CI smoke tests.
    OffScreen,
    /// Minimized without activation.
    Minimised,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputState {
    pub forward: bool,
    pub backward: bool,
    pub left: bool,
    pub right: bool,
    pub sprint: bool,
    pub jump: bool,
    pub cam_left: bool,
    pub cam_right: bool,
    pub reset_pressed: bool,
    pub next_level_pressed: bool,
    pub mute_toggled: bool,
    pub close_requested: bool,
    pub mouse_dx: f32,
    pub mouse_dy: f32,
}

#[cfg(windows)]
mod imp {
    use super::{InputState, Placement};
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
    const WM_SYSKEYDOWN: u32 = 0x0104;
    const WM_SYSKEYUP: u32 = 0x0105;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;

    const MK_LBUTTON: usize = 0x0001;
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

    const VK_SHIFT: usize = 0x10;
    const VK_ESCAPE: usize = 0x1B;
    const VK_SPACE: usize = 0x20;
    const VK_LEFT: usize = 0x25;
    const VK_UP: usize = 0x26;
    const VK_RIGHT: usize = 0x27;
    const VK_DOWN: usize = 0x28;

    #[derive(Default)]
    struct HeldKeys {
        w: bool,
        s: bool,
        a: bool,
        d: bool,
        up: bool,
        down: bool,
        left: bool,
        right: bool,
        q: bool,
        e: bool,
        shift: bool,
        space: bool,
        reset_edge: bool,
        next_edge: bool,
        mute_edge: bool,
        dragging: bool,
        last_mouse: (i32, i32),
        mouse_dx: f32,
        mouse_dy: f32,
    }

    struct WindowState {
        close_requested: AtomicBool,
        keys: RefCell<HeldKeys>,
    }

    impl WindowState {
        fn new() -> Self {
            Self {
                close_requested: AtomicBool::new(false),
                keys: RefCell::new(HeldKeys::default()),
            }
        }
    }

    fn decode_lparam_xy(lparam: isize) -> (i32, i32) {
        let x = (lparam as u16) as i16 as i32;
        let y = ((lparam >> 16) as u16) as i16 as i32;
        (x, y)
    }

    fn set_key(keys: &mut HeldKeys, vk: usize, down: bool, is_repeat: bool) -> bool {
        match vk {
            0x57 => keys.w = down,
            0x53 => keys.s = down,
            0x41 => keys.a = down,
            0x44 => keys.d = down,
            VK_UP => keys.up = down,
            VK_DOWN => keys.down = down,
            VK_LEFT => keys.left = down,
            VK_RIGHT => keys.right = down,
            0x51 => keys.q = down,
            0x45 => keys.e = down,
            VK_SHIFT => keys.shift = down,
            VK_SPACE => keys.space = down,
            0x52 if down && !is_repeat => keys.reset_edge = true,
            0x4E if down && !is_repeat => keys.next_edge = true,
            0x4D if down && !is_repeat => keys.mute_edge = true,
            _ => return false,
        }
        true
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
                    return 0;
                }
                WM_KILLFOCUS => {
                    let mut keys = state.keys.borrow_mut();
                    *keys = HeldKeys::default();
                    return 0;
                }
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    if wparam == VK_ESCAPE {
                        state.close_requested.store(true, Ordering::SeqCst);
                        return 0;
                    }
                    let is_repeat = (lparam & (1 << 30)) != 0;
                    let mut keys = state.keys.borrow_mut();
                    if set_key(&mut keys, wparam, true, is_repeat) {
                        return 0;
                    }
                }
                WM_KEYUP | WM_SYSKEYUP => {
                    let mut keys = state.keys.borrow_mut();
                    if set_key(&mut keys, wparam, false, false) {
                        return 0;
                    }
                }
                WM_LBUTTONDOWN => {
                    let pos = decode_lparam_xy(lparam);
                    let mut keys = state.keys.borrow_mut();
                    keys.dragging = true;
                    keys.last_mouse = pos;
                    return 0;
                }
                WM_LBUTTONUP => {
                    state.keys.borrow_mut().dragging = false;
                    return 0;
                }
                WM_MOUSEMOVE => {
                    let mut keys = state.keys.borrow_mut();
                    if keys.dragging && (wparam & MK_LBUTTON) != 0 {
                        let (x, y) = decode_lparam_xy(lparam);
                        let dx = x - keys.last_mouse.0;
                        let dy = y - keys.last_mouse.1;
                        keys.last_mouse = (x, y);
                        keys.mouse_dx += dx as f32 * 0.006;
                        keys.mouse_dy += dy as f32 * 0.006;
                    } else if (wparam & MK_LBUTTON) == 0 {
                        keys.dragging = false;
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

    pub struct Win32GameWindow {
        hwnd: Hwnd,
        width: usize,
        height: usize,
        state: Box<WindowState>,
        _not_send: PhantomData<*const ()>,
    }

    impl Win32GameWindow {
        pub fn open(
            title: &str,
            width: usize,
            height: usize,
            placement: Placement,
        ) -> Result<Self, String> {
            harden_process_dll_search();
            if width == 0 || height == 0 || width > i32::MAX as usize || height > i32::MAX as usize
            {
                return Err(format!("window size {width}x{height} is invalid"));
            }
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let class_name = wide("BroadswordGameWindow");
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
                    _not_send: PhantomData,
                })
            }
        }

        pub fn hwnd(&self) -> isize {
            self.hwnd
        }

        pub fn is_open(&self) -> bool {
            !self.state.close_requested.load(Ordering::SeqCst)
        }

        pub fn pump(&mut self) -> InputState {
            unsafe {
                let mut msg = Msg::default();
                while PeekMessageW(&mut msg, self.hwnd, 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let mut keys = self.state.keys.borrow_mut();
            let input = InputState {
                forward: keys.w || keys.up,
                backward: keys.s || keys.down,
                left: keys.a || keys.left,
                right: keys.d || keys.right,
                sprint: keys.shift,
                jump: keys.space,
                cam_left: keys.q,
                cam_right: keys.e,
                reset_pressed: keys.reset_edge,
                next_level_pressed: keys.next_edge,
                mute_toggled: keys.mute_edge,
                close_requested: self.state.close_requested.load(Ordering::SeqCst),
                mouse_dx: keys.mouse_dx,
                mouse_dy: keys.mouse_dy,
            };
            keys.reset_edge = false;
            keys.next_edge = false;
            keys.mute_edge = false;
            keys.mouse_dx = 0.0;
            keys.mouse_dy = 0.0;
            input
        }

        pub fn present_bgra(&mut self, buf: &[u8], width: usize, height: usize) -> Result<(), String> {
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
            if buf.len() != expected {
                return Err(format!(
                    "framebuffer buffer length {} != expected {}",
                    buf.len(),
                    expected
                ));
            }
            if unsafe { IsIconic(self.hwnd) } != 0 {
                return Ok(());
            }
            let info = BitmapInfo {
                header: BitmapInfoHeader {
                    size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    width: self.width as i32,
                    height: -(self.height as i32), // top-down BGRA8 DIB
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
                    buf.as_ptr() as *const c_void,
                    &info,
                    0, // DIB_RGB_COLORS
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

    impl Drop for Win32GameWindow {
        fn drop(&mut self) {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
    }
}

#[cfg(windows)]
pub use imp::Win32GameWindow;

#[cfg(not(windows))]
pub struct Win32GameWindow;

#[cfg(not(windows))]
impl Win32GameWindow {
    pub fn open(
        _title: &str,
        _width: usize,
        _height: usize,
        _placement: Placement,
    ) -> Result<Self, String> {
        Err("Win32GameWindow requires Windows".to_string())
    }

    pub fn hwnd(&self) -> isize {
        0
    }

    pub fn is_open(&self) -> bool {
        false
    }

    pub fn pump(&mut self) -> InputState {
        InputState {
            close_requested: true,
            ..InputState::default()
        }
    }

    pub fn present_bgra(&mut self, _buf: &[u8], _width: usize, _height: usize) -> Result<(), String> {
        Err("Win32GameWindow requires Windows".to_string())
    }
}

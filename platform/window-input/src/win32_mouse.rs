//! Holds the mouse in a window and tells how far it moves, for games that turn a view with it.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::null;

type Hwnd = isize;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// `RAWINPUTDEVICE`.
#[repr(C)]
struct Device {
    usage_page: u16,
    usage: u16,
    flags: u32,
    window: Hwnd,
}

/// `RAWINPUTHEADER`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Header {
    kind: u32,
    size: u32,
    device: isize,
    wparam: usize,
}

/// `RAWINPUT` of a mouse.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawMouse {
    header: Header,
    flags: u16,
    buttons: u32,
    raw_buttons: u32,
    x: i32,
    y: i32,
    extra: u32,
}

#[allow(clashing_extern_declarations)]
#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterRawInputDevices(devices: *const Device, count: u32, size: u32) -> i32;
    fn GetRawInputData(
        input: isize,
        command: u32,
        data: *mut c_void,
        size: *mut u32,
        header: u32,
    ) -> u32;
    fn ClipCursor(rect: *const Rect) -> i32;
    fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
    fn ClientToScreen(hwnd: Hwnd, point: *mut Point) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn SetCursorPos(x: i32, y: i32) -> i32;
    fn SetCursor(cursor: isize) -> isize;
    fn GetForegroundWindow() -> Hwnd;
    fn GetSystemMetrics(index: i32) -> i32;
}

const WM_MOVE: u32 = 0x0003;
const WM_SIZE: u32 = 0x0005;
const WM_SETFOCUS: u32 = 0x0007;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_SETCURSOR: u32 = 0x0020;
const WM_INPUT: u32 = 0x00FF;
const WM_MOUSEMOVE: u32 = 0x0200;
const HTCLIENT: u32 = 1;
const RIDEV_REMOVE: u32 = 1;
const RID_INPUT: u32 = 0x1000_0003;
const RIM_TYPEMOUSE: u32 = 0;
/// Remote desktops and virtual machines tell where the mouse is and not how far it went.
const MOUSE_MOVE_ABSOLUTE: u16 = 1;
const MOUSE_VIRTUAL_DESKTOP: u16 = 2;

/// What a message means while the mouse is held.
pub(crate) enum Told {
    /// It went this far, in pixels. Windows still wants the message.
    Moved(f32, f32),
    /// The window answers with this and does nothing else.
    Answer(isize),
}

#[derive(Default)]
pub(crate) struct HeldMouse {
    held: Cell<bool>,
    /// Where on the screen it was before, and where it goes back to.
    home: Cell<Point>,
    /// The last place of a mouse that tells places.
    place: Cell<Option<(i32, i32)>>,
}

impl HeldMouse {
    pub fn is_held(&self) -> bool {
        self.held.get()
    }

    /// Hides the mouse and keeps it in the window, or gives it back.
    pub fn hold(&self, hwnd: Hwnd, held: bool) {
        if self.held.get() == held {
            return;
        }
        let device = Device {
            usage_page: 1,
            usage: 2,
            flags: if held { 0 } else { RIDEV_REMOVE },
            window: if held { hwnd } else { 0 },
        };
        // SAFETY: one filled-in structure of the size given.
        let known = unsafe { RegisterRawInputDevices(&device, 1, size_of::<Device>() as u32) } != 0;
        if held && !known {
            return;
        }
        self.held.set(held);
        self.place.set(None);
        if held {
            let mut home = Point::default();
            // SAFETY: a writable point.
            unsafe { GetCursorPos(&mut home) };
            self.home.set(home);
            self.fence(hwnd);
        } else {
            let home = self.home.get();
            // SAFETY: calls without pointers besides none for no rectangle. Another program's
            // pointer is left where it is.
            unsafe {
                ClipCursor(null());
                if GetForegroundWindow() == hwnd {
                    SetCursorPos(home.x, home.y);
                }
            }
        }
    }

    /// Keeps the pointer inside the window, where clicks belong to it.
    fn fence(&self, hwnd: Hwnd) {
        let mut rect = Rect::default();
        let mut corner = Point::default();
        // SAFETY: writable structures and a window of this thread.
        unsafe {
            if GetForegroundWindow() != hwnd
                || GetClientRect(hwnd, &mut rect) == 0
                || ClientToScreen(hwnd, &mut corner) == 0
                || rect.right <= 0
                || rect.bottom <= 0
            {
                return;
            }
            let fence = Rect {
                left: corner.x,
                top: corner.y,
                right: corner.x + rect.right,
                bottom: corner.y + rect.bottom,
            };
            ClipCursor(&fence);
            SetCursor(0);
        }
    }

    /// Looks at a message before the window does. `None` is for messages that mean what they
    /// always do.
    pub fn message(&self, hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> Option<Told> {
        if !self.held.get() {
            return None;
        }
        match msg {
            WM_INPUT => {
                let (x, y) = self.moved(lparam)?;
                Some(Told::Moved(x, y))
            }
            WM_MOUSEMOVE => Some(Told::Answer(0)),
            WM_SETCURSOR if lparam as u32 & 0xFFFF == HTCLIENT => {
                // SAFETY: no cursor.
                unsafe { SetCursor(0) };
                Some(Told::Answer(1))
            }
            WM_SETFOCUS | WM_MOVE | WM_SIZE => {
                self.fence(hwnd);
                None
            }
            WM_KILLFOCUS => {
                self.place.set(None);
                // SAFETY: no rectangle.
                unsafe { ClipCursor(null()) };
                None
            }
            _ => {
                let _ = wparam;
                None
            }
        }
    }

    fn moved(&self, input: isize) -> Option<(f32, f32)> {
        let mut data = RawMouse::default();
        let mut size = size_of::<RawMouse>() as u32;
        // SAFETY: a writable structure and its size. Larger input, of keyboards or others, is
        // refused.
        let read = unsafe {
            GetRawInputData(
                input,
                RID_INPUT,
                (&raw mut data).cast(),
                &mut size,
                size_of::<Header>() as u32,
            )
        };
        if read == u32::MAX || read == 0 || data.header.kind != RIM_TYPEMOUSE {
            return None;
        }
        let whole = |first: i32| {
            // SAFETY: calls without pointers.
            unsafe { (GetSystemMetrics(first), GetSystemMetrics(first + 1)) }
        };
        let screen = if data.flags & MOUSE_VIRTUAL_DESKTOP != 0 {
            whole(78)
        } else {
            whole(0)
        };
        let (moved, place) = way(&data, self.place.get(), screen);
        self.place.set(place);
        moved.filter(|way| *way != (0.0, 0.0))
    }
}

impl Drop for HeldMouse {
    fn drop(&mut self) {
        if self.held.get() {
            // SAFETY: no rectangle.
            unsafe { ClipCursor(null()) };
        }
    }
}

/// A way in pixels.
type Way = (f32, f32);

/// How far a mouse went, and the place to compare the next one with.
fn way(
    data: &RawMouse,
    before: Option<(i32, i32)>,
    screen: (i32, i32),
) -> (Option<Way>, Option<(i32, i32)>) {
    if data.flags & MOUSE_MOVE_ABSOLUTE == 0 {
        return (Some((data.x as f32, data.y as f32)), None);
    }
    let pixels = |way: i32, size: i32| way as f32 * size as f32 / 65535.0;
    let moved = before.map(|(x, y)| (pixels(data.x - x, screen.0), pixels(data.y - y, screen.1)));
    (moved, Some((data.x, data.y)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn raw_input_has_the_layout_of_windows() {
        assert_eq!(size_of::<Device>(), 16);
        assert_eq!(size_of::<Header>(), 24);
        assert_eq!(size_of::<RawMouse>(), 48);
        assert_eq!(std::mem::offset_of!(RawMouse, x), 36);
    }

    #[test]
    fn places_become_ways() {
        let at = |flags, x, y| RawMouse {
            flags,
            x,
            y,
            ..RawMouse::default()
        };
        assert_eq!(way(&at(0, 3, -4), None, (1, 1)), (Some((3.0, -4.0)), None));
        let (first, place) = way(&at(1, 100, 100), None, (1920, 1080));
        assert_eq!((first, place), (None, Some((100, 100))));
        let (moved, _) = way(&at(1, 100 + 65535, 100), place, (1920, 1080));
        assert_eq!(moved, Some((1920.0, 0.0)));
    }
}

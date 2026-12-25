//! Connects a window to the screen reader.
//!
//! On Linux this is AT-SPI over D-Bus (Orca), on Windows UI Automation
//! (Narrator, NVDA, JAWS). Nothing is worked out until a screen reader asks:
//! from then on [`ScreenReader::is_active`] is true and every frame's tree goes
//! to [`ScreenReader::update`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use egui::accesskit::{
    ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, TreeUpdate,
};
use window_input::ui_window::{UiWindow, Waker};

/// Where a window is on the screen, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowPlace {
    /// `None` on Wayland, which does not tell.
    pub position: Option<(i32, i32)>,
    pub size: (u32, u32),
    pub focused: bool,
}

/// Shared with the thread the screen reader's questions arrive on.
#[derive(Clone)]
struct Mailbox {
    active: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<ActionRequest>>>,
    waker: Waker,
}

impl ActivationHandler for Mailbox {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.active.store(true, Ordering::Release);
        // The next frame brings the first tree.
        self.waker.wake();
        None
    }
}

impl ActionHandler for Mailbox {
    fn do_action(&mut self, request: ActionRequest) {
        if let Ok(mut requests) = self.requests.lock() {
            requests.push(request);
        }
        self.waker.wake();
    }
}

impl DeactivationHandler for Mailbox {
    fn deactivate_accessibility(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

/// One window's connection. Create it before the window is shown.
pub struct ScreenReader {
    adapter: platform::Adapter,
    mailbox: Mailbox,
    place: WindowPlace,
}

impl ScreenReader {
    pub fn new(window: &UiWindow) -> Self {
        let mailbox = Mailbox {
            active: Arc::new(AtomicBool::new(false)),
            requests: Arc::new(Mutex::new(Vec::new())),
            waker: window.waker(),
        };
        Self {
            adapter: platform::Adapter::new(window, &mailbox),
            mailbox,
            place: WindowPlace::default(),
        }
    }

    /// Whether a screen reader wants the tree.
    pub fn is_active(&self) -> bool {
        self.mailbox.active.load(Ordering::Acquire)
    }

    /// Whether the screen reader asked for something since the last frame.
    pub fn has_requests(&self) -> bool {
        self.mailbox.requests.lock().is_ok_and(|r| !r.is_empty())
    }

    /// What the screen reader asked controls to do.
    pub fn take_requests(&mut self) -> Vec<ActionRequest> {
        self.mailbox
            .requests
            .lock()
            .map(|mut requests| std::mem::take(&mut *requests))
            .unwrap_or_default()
    }

    /// Tells where the window is now and whether it has the keyboard.
    pub fn set_place(&mut self, place: WindowPlace) {
        if place != self.place {
            self.place = place;
            self.adapter.set_place(place);
        }
    }

    /// Passes on the tree of the last frame.
    pub fn update(&mut self, tree: TreeUpdate) {
        self.adapter.update(tree);
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use egui::accesskit::{Rect, TreeUpdate};

    pub(super) struct Adapter(accesskit_unix::Adapter);

    impl Adapter {
        pub(super) fn new(_: &super::UiWindow, mailbox: &super::Mailbox) -> Self {
            Self(accesskit_unix::Adapter::new(
                mailbox.clone(),
                mailbox.clone(),
                mailbox.clone(),
            ))
        }

        pub(super) fn set_place(&mut self, place: super::WindowPlace) {
            let (x, y) = place.position.unwrap_or_default();
            // The title bar's size is not known; the content is what matters.
            let area = Rect::new(
                f64::from(x),
                f64::from(y),
                f64::from(x) + f64::from(place.size.0),
                f64::from(y) + f64::from(place.size.1),
            );
            self.0.set_root_window_bounds(area, area);
            self.0.update_window_focus_state(place.focused);
        }

        pub(super) fn update(&mut self, tree: TreeUpdate) {
            self.0.update_if_active(|| tree);
        }
    }
}

#[cfg(windows)]
mod platform {
    use egui::accesskit::TreeUpdate;

    /// Listens on the window itself, so focus and position need no help.
    pub(super) struct Adapter(accesskit_windows::SubclassingAdapter);

    impl Adapter {
        pub(super) fn new(window: &super::UiWindow, mailbox: &super::Mailbox) -> Self {
            let window_input::desktop::NativeWindowHandle::Win32 { hwnd, .. } =
                window.native_handle()
            else {
                unreachable!("a window on Windows has a Win32 handle")
            };
            Self(accesskit_windows::SubclassingAdapter::new(
                accesskit_windows::HWND(hwnd as _),
                mailbox.clone(),
                mailbox.clone(),
            ))
        }

        pub(super) fn set_place(&mut self, _: super::WindowPlace) {}

        pub(super) fn update(&mut self, tree: TreeUpdate) {
            if let Some(events) = self.0.update_if_active(|| tree) {
                events.raise();
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    pub(super) struct Adapter;

    impl Adapter {
        pub(super) fn new(_: &super::UiWindow, _: &super::Mailbox) -> Self {
            Self
        }
        pub(super) fn set_place(&mut self, _: super::WindowPlace) {}
        pub(super) fn update(&mut self, _: egui::accesskit::TreeUpdate) {}
    }
}

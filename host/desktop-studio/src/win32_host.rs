//! Desktop window host backed by `window_input::desktop::DesktopWindow`, `gpu::SurfacePresenter`
//! (with `DesktopWindow::present_bgra` GDI fallback), and `window_input` pen/QPC latency telemetry.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use editor_shell::hotkey::{Chord, Modifiers};

use crate::studio_shell::StudioId;
#[cfg(not(windows))]
use gpu::NativeSurfaceTarget;
use gpu::{OffscreenPresenter, SurfacePresenter};
#[cfg(not(windows))]
use window_input::desktop::NativeWindowHandle;
use window_input::desktop::{DesktopEvent, DesktopPlacement, DesktopWindow, DesktopWindowOptions};
use window_input::events::{EventKind, InputEvent, MouseButton, WindowId};
use window_input::latency::{Clock, LatencyRecorder, LatencySummary, QpcClock};

use crate::viewport::{StudioFramebuffer, studio_by_index};

/// Active presentation backend used by [`Win32Window`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenterMode {
    WgpuSurface,
    GdiFallback,
    SdlSoftware,
    HeadlessGpu,
    HeadlessCpu,
}

impl PresenterMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WgpuSurface => "wgpu-surface",
            Self::GdiFallback => "gdi-fallback",
            Self::SdlSoftware => "sdl-software",
            Self::HeadlessGpu => "headless-gpu",
            Self::HeadlessCpu => "headless-cpu",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Visible interactive window (default when launched by user).
    Normal,
    /// Off-screen without activation (`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`) for CI/smoke tests.
    /// On Linux, maps to [`Self::Headless`] per `review/linux-window-plan/PLAN.md` D3(a).
    OffScreen,
    /// Minimized without activation.
    Minimised,
    /// Headless host without opening a native OS window.
    Headless,
}

fn to_desktop_placement(placement: Placement) -> Option<DesktopPlacement> {
    match placement {
        Placement::Normal => Some(DesktopPlacement::Normal),
        Placement::Minimised => Some(DesktopPlacement::Minimised),
        Placement::Headless => None,
        Placement::OffScreen => {
            if cfg!(target_os = "linux") {
                None
            } else {
                Some(DesktopPlacement::OffScreen)
            }
        }
    }
}

#[cfg(not(windows))]
fn native_surface_target(handle: NativeWindowHandle) -> NativeSurfaceTarget {
    match handle {
        NativeWindowHandle::Win32 { hwnd, hinstance } => {
            NativeSurfaceTarget::Win32 { hwnd, hinstance }
        }
        NativeWindowHandle::Wayland { display, surface } => {
            NativeSurfaceTarget::Wayland { display, surface }
        }
        NativeWindowHandle::Xlib {
            display,
            window,
            screen,
        } => NativeSurfaceTarget::Xlib {
            display,
            window,
            screen,
        },
    }
}

fn pack_rgba8_from_argb32(pixels: &[u32], out: &mut Vec<u8>) {
    let needed = pixels.len() * 4;
    if out.len() != needed {
        out.resize(needed, 255);
    }
    for (dst, &px) in out.as_chunks_mut::<4>().0.iter_mut().zip(pixels.iter()) {
        dst[0] = ((px >> 16) & 0xFF) as u8;
        dst[1] = ((px >> 8) & 0xFF) as u8;
        dst[2] = (px & 0xFF) as u8;
        dst[3] = ((px >> 24) & 0xFF) as u8;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HostEvent {
    SelectStudio(StudioId),
    FunctionKey(u8),
    /// A key press the app resolves through the shortcut keymap. An unchanged
    /// key acts as [`HostKey::default_event`].
    Key(HostKey),
    /// Ctrl+Shift+P.
    ToggleCommandPalette,
    /// F9: background jobs, artifacts, files and document runs.
    ToggleJobsPanel,
    OrbitDelta {
        dyaw: f32,
        dpitch: f32,
    },
    PanDelta {
        dx: f32,
        dy: f32,
    },
    ZoomFactor(f32),
    ResetViewportCamera,
    TogglePathTraced,
    CycleViewportAov,
    CycleGizmoMode,
    AdjustExposureEv(f32),
    AdjustLightingIntensity(f32),
    TransformSelected {
        dpos: [f32; 3],
        drot: [f32; 3],
        dscale: [f32; 3],
    },
    ToggleAdaptive,
    CycleAdaptiveViz,
    ToggleSculptMode,
    CyclePlacementTool,
    Undo,
    Redo,
    DeleteSelected,
    /// Ctrl+L / Ctrl+Shift+L export or reload the scratch level. Inside
    /// editors with their own document, Ctrl+S and Ctrl+O map here.
    SaveLevel,
    LoadLevel,
    /// Ctrl+S: save the current project (Save As when untitled).
    SaveProject,
    /// Ctrl+Shift+S: save under a typed path.
    SaveProjectAs,
    /// Ctrl+O: open a project from a typed path.
    OpenProject,
    /// Ctrl+N: start an untitled project.
    NewProject,
    TogglePlaytest,
    PlaytestMove {
        forward: f32,
        right: f32,
    },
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
    Pen(window_input::pen::PenSample),
    PointerCancel,
    PenPressure {
        pressure: f32,
        tilt_x: i32,
        tilt_y: i32,
        is_pen: bool,
    },
    Click {
        x: i32,
        y: i32,
    },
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

const VK_BACK: usize = 0x08;
const VK_TAB: usize = 0x09;
const VK_RETURN: usize = 0x0D;
const VK_ESCAPE: usize = 0x1B;
const VK_MENU: i32 = 0x12;
const VK_F1: usize = 0x70;
const VK_F4: usize = 0x73;
const VK_F9: usize = 0x78;
const VK_F24: usize = 0x87;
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

pub struct Win32Window {
    inner: Option<DesktopWindow>,
    width: usize,
    height: usize,
    clock: QpcClock,
    surface_presenter: Option<SurfacePresenter>,
    offscreen_presenter: Option<OffscreenPresenter>,
    presenter_mode: PresenterMode,
    rgba_scratch: Vec<u8>,
    bgra_scratch: Vec<u8>,
    latency_recorder: LatencyRecorder,
    last_present_latency_ms: Option<f32>,
    text_capture: AtomicBool,
    closed: bool,
    awaiting_dialog_frame: bool,
    left_dragging: bool,
    right_dragging: bool,
    middle_dragging: bool,
    last_mouse: (i32, i32),
    last_input_us: Option<u64>,
    input_events: Vec<InputEvent>,
}

/// One key press from the window, before the shortcut keymap is applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostKey {
    /// Windows virtual-key code. The Linux backend reports the same codes.
    pub vk: usize,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// The OS repeated a held key.
    pub repeat: bool,
    /// Text input was captured when the key went down.
    pub captured: bool,
}

impl HostKey {
    /// The chord as the keymap may spell it, the common name first. Empty for
    /// keys that have no name, such as a modifier on its own.
    #[must_use]
    pub fn chords(self) -> Vec<Chord> {
        key_names(self.vk)
            .into_iter()
            .map(|key| Chord {
                mods: Modifiers {
                    ctrl: self.ctrl,
                    shift: self.shift,
                    alt: self.alt,
                    meta: false,
                },
                key,
            })
            .collect()
    }

    /// What the key does when the keymap leaves it alone.
    #[must_use]
    pub fn default_event(self) -> Option<HostEvent> {
        if self.vk == 0x50 && self.ctrl && self.shift && !self.alt {
            return Some(HostEvent::ToggleCommandPalette);
        }
        if self.vk == VK_F9 && !self.ctrl && !self.shift && !self.alt {
            return Some(HostEvent::ToggleJobsPanel);
        }
        if self.captured {
            text_capture_key(self.vk, self.ctrl, self.shift)
        } else {
            studio_key(self.vk, self.ctrl, self.shift)
        }
    }

    /// The key cannot be typed text, so it stays a shortcut during text entry.
    fn is_command(self) -> bool {
        self.ctrl || self.alt || self.vk == VK_TAB || (VK_F1..=VK_F24).contains(&self.vk)
    }
}

/// Names of a key in `editor_shell::hotkey` chords. That parser does not unify
/// spellings, so every accepted one is listed.
fn key_names(vk: usize) -> Vec<String> {
    let names: &[&str] = match vk {
        0x30..=0x39 | 0x41..=0x5A => return vec![char::from(vk as u8).to_string()],
        VK_F1..=VK_F24 => return vec![format!("F{}", vk - VK_F1 + 1)],
        0x60..=0x69 => {
            let digit = vk - 0x60;
            return vec![format!("NUMPAD{digit}"), format!("NUM{digit}")];
        }
        VK_BACK => &["BACKSPACE", "BS"],
        VK_TAB => &["TAB"],
        VK_RETURN => &["ENTER", "RETURN"],
        VK_ESCAPE => &["ESCAPE", "ESC"],
        VK_SPACE => &["SPACE"],
        VK_PRIOR => &["PAGEUP", "PGUP"],
        VK_NEXT => &["PAGEDOWN", "PGDN"],
        VK_END => &["END"],
        VK_HOME => &["HOME"],
        VK_LEFT => &["LEFT", "ARROWLEFT"],
        VK_UP => &["UP", "ARROWUP"],
        VK_RIGHT => &["RIGHT", "ARROWRIGHT"],
        VK_DOWN => &["DOWN", "ARROWDOWN"],
        0x2D => &["INSERT", "INS"],
        0x2E => &["DELETE", "DEL"],
        VK_ADD => &["PLUS"],
        VK_SUBTRACT => &["MINUS", "-"],
        0xBA => &["SEMICOLON", ";"],
        VK_OEM_PLUS => &["EQUAL", "EQUALS", "=", "PLUS"],
        0xBC => &["COMMA", ","],
        VK_OEM_MINUS => &["MINUS", "-"],
        0xBE => &["PERIOD", "."],
        0xBF => &["SLASH", "/"],
        0xC0 => &["BACKTICK", "GRAVE", "`"],
        VK_OEM_4 => &["BRACKETLEFT", "["],
        0xDC => &["BACKSLASH", "\\"],
        VK_OEM_6 => &["BRACKETRIGHT", "]"],
        0xDE => &["QUOTE", "APOSTROPHE", "'"],
        _ => &[],
    };
    names.iter().map(|name| (*name).to_string()).collect()
}

/// Translates a key press into the event the window sends to the app.
///
/// Escape and plain typing keys are fixed. Every other named key is sent as
/// [`HostEvent::Key`], because only the app knows the current keymap.
#[must_use]
pub fn translate_key_down(key: HostKey) -> Option<HostEvent> {
    if (VK_F1..=VK_F4).contains(&key.vk) && !key.repeat && !key.ctrl && !key.shift && !key.alt {
        return Some(HostEvent::FunctionKey((key.vk - VK_F1 + 1) as u8));
    }
    if key.captured {
        // Holding Enter must not submit a path and then confirm the overwrite.
        if key.vk == VK_RETURN && key.repeat {
            return None;
        }
        if !key.is_command() || matches!(key.vk, VK_RETURN | VK_ESCAPE) {
            return text_capture_key(key.vk, key.ctrl, key.shift);
        }
    } else if key.vk == VK_ESCAPE {
        return Some(HostEvent::Close);
    }
    (!key_names(key.vk).is_empty()).then_some(HostEvent::Key(key))
}

thread_local! {
    /// Set by the app while the command palette or jobs panel is open.
    static OVERLAY_TEXT_CAPTURE: Cell<bool> = const { Cell::new(false) };
}

/// Asks the window on this thread to capture text for a Studio overlay. The
/// app and its window share the event loop thread, and the next
/// [`Win32Window::set_text_capture`] applies the request.
pub(crate) fn request_overlay_text_capture(enabled: bool) {
    OVERLAY_TEXT_CAPTURE.set(enabled);
}

/// Keys while text input is captured (Dev editor, notebook, typed prompts).
/// Printable keys arrive as text; project and quick save shortcuts stay
/// available so Ctrl+Shift+S, Ctrl+O, Ctrl+N, F6 and F7 behave the same as
/// outside text entry.
fn text_capture_key(vk: usize, ctrl: bool, shift: bool) -> Option<HostEvent> {
    Some(match vk {
        VK_ESCAPE => HostEvent::TextEscape,
        VK_BACK => HostEvent::TextBackspace,
        VK_RETURN => HostEvent::TextEnter,
        VK_UP => HostEvent::TextCursorMove(-1),
        VK_DOWN => HostEvent::TextCursorMove(1),
        VK_LEFT => HostEvent::TextColMove(-1),
        VK_RIGHT => HostEvent::TextColMove(1),
        VK_HOME => HostEvent::TextHome,
        VK_END => HostEvent::TextEnd,
        VK_PRIOR => HostEvent::TextCursorMove(-10),
        VK_NEXT => HostEvent::TextCursorMove(10),
        0x46 if ctrl => HostEvent::DevFindNext,
        0x4A if ctrl => HostEvent::DevJumpError,
        0x4E if ctrl => HostEvent::NewProject,
        0x4F if ctrl => HostEvent::OpenProject,
        0x53 if ctrl && shift => HostEvent::SaveProjectAs,
        0x53 if ctrl => HostEvent::DevSaveFile,
        0x59 if ctrl => HostEvent::Redo,
        0x5A if ctrl => HostEvent::Undo,
        0x75 => HostEvent::QuickSaveSession,
        0x76 => HostEvent::QuickLoadSession,
        _ => return None,
    })
}

/// Keys outside text entry, before the keymap. Escape is not listed: it always
/// asks to close.
fn studio_key(vk: usize, ctrl: bool, shift: bool) -> Option<HostEvent> {
    Some(match vk {
        0x31..=0x39 => HostEvent::SelectStudio(studio_by_index(vk - 0x31)?),
        0x41 => HostEvent::PlaytestMove {
            forward: 0.0,
            right: -1.0,
        },
        0x42 => HostEvent::CyclePlacementTool,
        0x43 if !ctrl => HostEvent::CycleViewportAov,
        0x44 => HostEvent::PlaytestMove {
            forward: 0.0,
            right: 1.0,
        },
        0x45 if !ctrl => {
            let delta = if shift { -0.25 } else { 0.25 };
            HostEvent::AdjustExposureEv(delta)
        }
        0x46 if ctrl => HostEvent::DevFindNext,
        0x46 if !ctrl => HostEvent::ResetViewportCamera,
        0x47 => HostEvent::ToggleAdaptive,
        0x4A if ctrl => HostEvent::DevJumpError,
        0x4C if ctrl && shift => HostEvent::LoadLevel,
        0x4C if ctrl => HostEvent::SaveLevel,
        0x4C => HostEvent::CycleSunAngle,
        0x4D if !ctrl => HostEvent::CycleBiome,
        0x4E if ctrl => HostEvent::NewProject,
        0x4E => HostEvent::ToggleHeroAnim,
        0x4F if ctrl => HostEvent::OpenProject,
        0x50 => HostEvent::TogglePlaytest,
        0x51 if !ctrl => HostEvent::CycleGizmoMode,
        0x52 => HostEvent::RunPreset,
        0x53 if ctrl && shift => HostEvent::SaveProjectAs,
        0x53 if ctrl => HostEvent::SaveProject,
        0x53 => HostEvent::ToggleSculptMode,
        0x54 if !ctrl => HostEvent::TogglePathTraced,
        0x55 => HostEvent::ToggleGpuVisBuffer,
        0x56 => HostEvent::CycleAdaptiveViz,
        0x57 => HostEvent::PlaytestMove {
            forward: 1.0,
            right: 0.0,
        },
        0x58 => HostEvent::PlaytestMove {
            forward: -1.0,
            right: 0.0,
        },
        0x59 if ctrl => HostEvent::Redo,
        0x5A if ctrl => HostEvent::Undo,
        0x2E | 0x08 => HostEvent::DeleteSelected,
        0x74 => HostEvent::ExportAndPlayLevel,
        0x75 => HostEvent::QuickSaveSession,
        0x76 => HostEvent::QuickLoadSession,
        0x77 => HostEvent::PackagePortableGame,
        VK_ADD | VK_OEM_PLUS => HostEvent::ZoomFactor(0.82),
        VK_SUBTRACT | VK_OEM_MINUS => HostEvent::ZoomFactor(1.22),
        VK_OEM_4 => {
            if shift {
                HostEvent::AdjustBrushStrength(-0.25)
            } else {
                HostEvent::AdjustBrushRadius(-0.75)
            }
        }
        VK_OEM_6 => {
            if shift {
                HostEvent::AdjustBrushStrength(0.25)
            } else {
                HostEvent::AdjustBrushRadius(0.75)
            }
        }
        VK_SPACE => HostEvent::TogglePause,
        VK_LEFT => HostEvent::OrbitDelta {
            dyaw: -0.10,
            dpitch: 0.0,
        },
        VK_RIGHT => HostEvent::OrbitDelta {
            dyaw: 0.10,
            dpitch: 0.0,
        },
        VK_UP => HostEvent::OrbitDelta {
            dyaw: 0.0,
            dpitch: -0.08,
        },
        VK_DOWN => HostEvent::OrbitDelta {
            dyaw: 0.0,
            dpitch: 0.08,
        },
        VK_PRIOR => HostEvent::TextCursorMove(-10),
        VK_NEXT => HostEvent::TextCursorMove(10),
        _ => return None,
    })
}

impl Win32Window {
    pub fn open(
        title: &str,
        width: usize,
        height: usize,
        placement: Placement,
    ) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err(format!("window size {width}x{height} is invalid"));
        }

        let Some(desktop_placement) = to_desktop_placement(placement) else {
            let offscreen_presenter = gpu::shared_context()
                .and_then(|ctx| OffscreenPresenter::new(ctx, width as u32, height as u32))
                .ok();
            let presenter_mode = if offscreen_presenter.is_some() {
                PresenterMode::HeadlessGpu
            } else {
                PresenterMode::HeadlessCpu
            };
            return Ok(Self {
                inner: None,
                width,
                height,
                clock: QpcClock::new(),
                surface_presenter: None,
                offscreen_presenter,
                presenter_mode,
                rgba_scratch: Vec::new(),
                bgra_scratch: Vec::new(),
                latency_recorder: LatencyRecorder::new(),
                last_present_latency_ms: None,
                text_capture: AtomicBool::new(false),
                closed: false,
                awaiting_dialog_frame: false,
                left_dragging: false,
                right_dragging: false,
                middle_dragging: false,
                last_mouse: (0, 0),
                last_input_us: None,
                input_events: Vec::new(),
            });
        };

        let inner = DesktopWindow::open(
            title,
            width,
            height,
            desktop_placement,
            DesktopWindowOptions {
                class_name: "BroadswordDesktopStudioWindow",
                use_arrow_cursor: true,
                offscreen_tool_ex_style: true,
                global_message_pump: false,
            },
        )?;

        inner.enable_direct_pen();
        let force_gdi = std::env::var("BROADSWORD_FORCE_GDI")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let surface_presenter = if placement == Placement::Minimised || force_gdi {
            None
        } else {
            #[cfg(windows)]
            {
                if let Ok(ctx) = gpu::shared_context() {
                    SurfacePresenter::from_win32_hwnd_with_context(
                        ctx,
                        inner.hwnd(),
                        inner.hinstance(),
                        width as u32,
                        height as u32,
                    )
                    .ok()
                } else {
                    SurfacePresenter::from_win32_hwnd(
                        inner.hwnd(),
                        inner.hinstance(),
                        width as u32,
                        height as u32,
                    )
                    .ok()
                }
            }
            #[cfg(not(windows))]
            {
                let target = native_surface_target(inner.native_handle());
                // SAFETY: `inner` owns the native Wayland/Xlib window and is dropped
                // strictly after `surface_presenter` in `Drop for Win32Window`.
                let created = unsafe {
                    if let Ok(ctx) = gpu::shared_context() {
                        SurfacePresenter::from_native_with_context(
                            ctx,
                            target,
                            width as u32,
                            height as u32,
                        )
                        .or_else(|_| {
                            SurfacePresenter::from_native(target, width as u32, height as u32)
                        })
                    } else {
                        SurfacePresenter::from_native(target, width as u32, height as u32)
                    }
                };
                match created {
                    Ok(presenter) => {
                        inner.mark_gpu_surface_created();
                        Some(presenter)
                    }
                    Err(err) => {
                        eprintln!(
                            "broadsword_studio: Vulkan surface presenter unavailable ({err}); falling back to sdl-software"
                        );
                        None
                    }
                }
            }
        };
        let fallback_mode = if cfg!(target_os = "linux") {
            PresenterMode::SdlSoftware
        } else {
            PresenterMode::GdiFallback
        };
        let presenter_mode = if surface_presenter.is_some() {
            PresenterMode::WgpuSurface
        } else {
            fallback_mode
        };

        Ok(Self {
            inner: Some(inner),
            width,
            height,
            clock: QpcClock::new(),
            surface_presenter,
            offscreen_presenter: None,
            presenter_mode,
            rgba_scratch: vec![255_u8; width * height * 4],
            bgra_scratch: vec![0_u8; width * height * 4],
            latency_recorder: LatencyRecorder::new(),
            last_present_latency_ms: None,
            text_capture: AtomicBool::new(false),
            closed: false,
            awaiting_dialog_frame: false,
            left_dragging: false,
            right_dragging: false,
            middle_dragging: false,
            last_mouse: (0, 0),
            last_input_us: None,
            input_events: Vec::new(),
        })
    }

    pub fn clock(&self) -> &QpcClock {
        self.inner
            .as_ref()
            .map_or(&self.clock, DesktopWindow::clock)
    }

    fn mark_input(&mut self, t0_us: u64) {
        if self.last_input_us.is_none() {
            self.last_input_us = Some(t0_us);
        }
    }

    fn push_input_event(&mut self, t0_us: u64, kind: EventKind) {
        let t1_us = self.clock().now_us().max(t0_us);
        if self.input_events.len() >= 1024 {
            self.input_events.drain(..512);
        }
        self.input_events.push(InputEvent {
            window: WindowId(1),
            t0_us,
            t1_us,
            kind,
        });
    }

    pub fn hwnd(&self) -> isize {
        self.inner.as_ref().map_or(0, DesktopWindow::hwnd)
    }

    pub fn has_focus(&self) -> bool {
        self.inner.as_ref().is_some_and(DesktopWindow::has_focus)
    }

    pub fn backend_name(&self) -> &'static str {
        self.inner
            .as_ref()
            .map_or("headless", DesktopWindow::backend_name)
    }

    pub const fn presenter_mode(&self) -> PresenterMode {
        self.presenter_mode
    }

    pub fn presenter_adapter_name(&self) -> Option<&str> {
        self.surface_presenter
            .as_ref()
            .map(SurfacePresenter::adapter_name)
            .or_else(|| {
                self.offscreen_presenter
                    .as_ref()
                    .map(OffscreenPresenter::adapter_name)
            })
    }

    pub fn presenter_present_mode(&self) -> Option<gpu::wgpu::PresentMode> {
        self.surface_presenter
            .as_ref()
            .map(SurfacePresenter::present_mode)
    }

    pub fn presenter_present_mode_name(&self) -> Option<&'static str> {
        self.presenter_present_mode().map(|m| match m {
            gpu::wgpu::PresentMode::AutoVsync => "auto-vsync",
            gpu::wgpu::PresentMode::AutoNoVsync => "auto-no-vsync",
            gpu::wgpu::PresentMode::Fifo => "fifo",
            gpu::wgpu::PresentMode::FifoRelaxed => "fifo-relaxed",
            gpu::wgpu::PresentMode::Immediate => "immediate",
            gpu::wgpu::PresentMode::Mailbox => "mailbox",
        })
    }

    pub fn presenter_skipped_frames(&self) -> u64 {
        self.surface_presenter
            .as_ref()
            .map_or(0, SurfacePresenter::skipped_frames)
    }

    /// Reads back the last GPU-presented RGBA8 frame (headless GPU or Linux swapchain
    /// capture when `FORGE_SURFACE_READBACK=1` is enabled and supported).
    pub fn read_back_presented_rgba8(&mut self) -> Result<Vec<u8>, String> {
        if let Some(ref mut presenter) = self.surface_presenter {
            return presenter
                .read_back_rgba8()
                .map_err(|e| format!("surface readback failed: {e}"));
        }
        if let Some(ref mut offscreen) = self.offscreen_presenter {
            return offscreen
                .read_back_rgba8()
                .map_err(|e| format!("offscreen readback failed: {e}"));
        }
        Err("no GPU presenter active for readback".to_string())
    }

    pub fn latency_summary(&self) -> Option<LatencySummary> {
        self.latency_recorder.summary()
    }

    pub fn drain_input_log(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.input_events)
    }

    /// Captures text for a prompt or editor, or for an open Studio overlay.
    pub fn set_text_capture(&self, enabled: bool) {
        let enabled = enabled || OVERLAY_TEXT_CAPTURE.get();
        self.text_capture.store(enabled, Ordering::Relaxed);
        if let Some(ref inner) = self.inner {
            inner.set_text_input(enabled);
        }
    }

    pub fn pump(&mut self) -> Vec<HostEvent> {
        self.pump_input(false, None)
    }

    pub(crate) fn pump_trail(
        &mut self,
        live: &mut crate::habit_editor::live::Playback,
    ) -> Vec<HostEvent> {
        self.pump_input(false, Some(live))
    }

    /// A modal button needs the final position and an actual release.
    pub fn pump_dialog(&mut self) -> Vec<HostEvent> {
        self.pump_input(true, None)
    }

    fn pump_input(
        &mut self,
        dialog: bool,
        mut live: Option<&mut crate::habit_editor::live::Playback>,
    ) -> Vec<HostEvent> {
        let events = match self.inner.as_mut() {
            Some(inner) => inner.pump_events(),
            None => Vec::new(),
        };
        let mut out = Vec::new();
        for ev in events {
            if let Some(game) = live.as_deref_mut()
                && game.capture(ev)
            {
                if let DesktopEvent::KeyDown { vk, t0_us, .. } = ev {
                    self.mark_input(t0_us);
                    self.push_input_event(
                        t0_us,
                        EventKind::Key {
                            code: vk as u32,
                            down: true,
                        },
                    );
                }
                continue;
            }
            match ev {
                DesktopEvent::Close => {
                    let t0 = self.clock().now_us();
                    self.mark_input(t0);
                    self.closed = true;
                    self.push_input_event(t0, EventKind::Close);
                    out.push(HostEvent::Close);
                }
                DesktopEvent::KeyDown {
                    vk,
                    ctrl,
                    shift,
                    t0_us,
                    is_repeat,
                } => {
                    self.mark_input(t0_us);
                    self.push_input_event(
                        t0_us,
                        EventKind::Key {
                            code: vk as u32,
                            down: true,
                        },
                    );
                    let event = translate_key_down(HostKey {
                        vk,
                        ctrl,
                        shift,
                        alt: self
                            .inner
                            .as_ref()
                            .is_some_and(|w| w.is_foreground_key_down(VK_MENU)),
                        repeat: is_repeat,
                        captured: self.text_capture.load(Ordering::Relaxed),
                    });
                    if event == Some(HostEvent::Close) {
                        self.closed = true;
                    }
                    out.extend(event);
                }
                DesktopEvent::Char(ch) => {
                    if self.text_capture.load(Ordering::Relaxed) {
                        out.push(HostEvent::TextChar(ch));
                    }
                }
                DesktopEvent::Pen(sample) => {
                    use window_input::pen::PenPhase;
                    if matches!(sample.phase, PenPhase::Down | PenPhase::Move) {
                        self.push_input_event(
                            sample.t0_us,
                            EventKind::Pen {
                                x: sample.x,
                                y: sample.y,
                                pressure: sample.pressure,
                                tilt_x: sample.tilt_x,
                                tilt_y: sample.tilt_y,
                                rotation: sample.rotation,
                            },
                        );
                    }
                    out.push(HostEvent::Pen(sample));
                }
                DesktopEvent::PointerPen {
                    x,
                    y,
                    pressure,
                    tilt_x,
                    tilt_y,
                    t0_us,
                } => {
                    self.mark_input(t0_us);
                    self.push_input_event(
                        t0_us,
                        EventKind::Pen {
                            x,
                            y,
                            pressure,
                            tilt_x,
                            tilt_y,
                            rotation: 0,
                        },
                    );
                    out.push(HostEvent::PenPressure {
                        pressure,
                        tilt_x: i32::from(tilt_x),
                        tilt_y: i32::from(tilt_y),
                        is_pen: true,
                    });
                }
                // Only a window that holds the mouse sends it, and this one never does.
                DesktopEvent::MouseMotion { .. } => {}
                DesktopEvent::PointerUp => {
                    out.push(HostEvent::PenPressure {
                        pressure: 1.0,
                        tilt_x: 0,
                        tilt_y: 0,
                        is_pen: false,
                    });
                }
                DesktopEvent::MouseButton {
                    button,
                    down,
                    x,
                    y,
                    shift,
                    t0_us,
                } => match (button, down) {
                    (MouseButton::Left, true) => {
                        self.mark_input(t0_us);
                        self.left_dragging = true;
                        self.last_mouse = (x, y);
                        self.push_input_event(
                            t0_us,
                            EventKind::MouseButton {
                                button: MouseButton::Left,
                                down: true,
                                x,
                                y,
                            },
                        );
                        out.push(HostEvent::Click { x, y });
                        out.push(HostEvent::ViewportPointerDown {
                            x,
                            y,
                            right_button: false,
                            shift,
                        });
                    }
                    (MouseButton::Left, false) => {
                        if dialog && self.left_dragging {
                            // Validate the actual release even when another button
                            // has changed last_mouse since the last left drag.
                            out.push(HostEvent::ViewportPointerDrag {
                                x,
                                y,
                                dx: x - self.last_mouse.0,
                                dy: y - self.last_mouse.1,
                                right_button: false,
                                shift,
                            });
                        }
                        self.left_dragging = false;
                        self.push_input_event(
                            t0_us,
                            EventKind::MouseButton {
                                button: MouseButton::Left,
                                down: false,
                                x,
                                y,
                            },
                        );
                        out.push(HostEvent::ViewportPointerUp);
                    }
                    (MouseButton::Right, true) => {
                        self.right_dragging = true;
                        self.last_mouse = (x, y);
                        self.push_input_event(
                            t0_us,
                            EventKind::MouseButton {
                                button: MouseButton::Right,
                                down: true,
                                x,
                                y,
                            },
                        );
                        out.push(HostEvent::ViewportPointerDown {
                            x,
                            y,
                            right_button: true,
                            shift,
                        });
                    }
                    (MouseButton::Right, false) => {
                        self.right_dragging = false;
                        self.push_input_event(
                            t0_us,
                            EventKind::MouseButton {
                                button: MouseButton::Right,
                                down: false,
                                x,
                                y,
                            },
                        );
                    }
                    (MouseButton::Middle, true) => {
                        if dialog {
                            out.push(HostEvent::PointerCancel);
                        }
                        self.middle_dragging = true;
                        self.last_mouse = (x, y);
                    }
                    (MouseButton::Middle, false) => {
                        self.middle_dragging = false;
                    }
                },
                DesktopEvent::MouseWheel { delta } => {
                    let notches = delta as f32 / 120.0;
                    out.push(HostEvent::ZoomFactor(0.85_f32.powf(notches)));
                }
                DesktopEvent::MouseMove {
                    x,
                    y,
                    lbutton,
                    rbutton,
                    mbutton,
                    shift,
                    t0_us,
                } => {
                    if lbutton && self.left_dragging {
                        self.mark_input(t0_us);
                        let (lx, ly) = self.last_mouse;
                        let dx = x - lx;
                        let dy = y - ly;
                        self.last_mouse = (x, y);
                        self.push_input_event(t0_us, EventKind::MouseMove { x, y });
                        out.push(HostEvent::ViewportPointerDrag {
                            x,
                            y,
                            dx,
                            dy,
                            right_button: false,
                            shift,
                        });
                    } else if !lbutton && self.left_dragging {
                        self.left_dragging = false;
                        out.push(if dialog {
                            HostEvent::PointerCancel
                        } else {
                            HostEvent::ViewportPointerUp
                        });
                    }
                    if rbutton && self.right_dragging {
                        let (lx, ly) = self.last_mouse;
                        let dx = x - lx;
                        let dy = y - ly;
                        self.last_mouse = (x, y);
                        out.push(HostEvent::ViewportPointerDrag {
                            x,
                            y,
                            dx,
                            dy,
                            right_button: true,
                            shift,
                        });
                    } else if !rbutton {
                        self.right_dragging = false;
                    }
                    if mbutton && self.middle_dragging {
                        let (lx, ly) = self.last_mouse;
                        let dx = (x - lx) as f32;
                        let dy = (y - ly) as f32;
                        self.last_mouse = (x, y);
                        if dx != 0.0 || dy != 0.0 {
                            out.push(HostEvent::PanDelta { dx, dy });
                        }
                    } else if !mbutton {
                        self.middle_dragging = false;
                    }
                }
                DesktopEvent::KillFocus | DesktopEvent::PointerCancel => {
                    self.left_dragging = false;
                    self.right_dragging = false;
                    self.middle_dragging = false;
                    out.push(HostEvent::PointerCancel);
                }
                // Nothing in Studio shows names of gamepad buttons.
                DesktopEvent::KeyUp { .. }
                | DesktopEvent::GamepadConnected { .. }
                | DesktopEvent::GamepadRemoved { .. } => {}
                DesktopEvent::GamepadAxis {
                    gamepad,
                    axis,
                    value,
                    t0_us,
                    ..
                } => {
                    self.push_input_event(
                        t0_us,
                        EventKind::GamepadAxis {
                            gamepad,
                            axis,
                            value,
                        },
                    );
                }
                DesktopEvent::GamepadButton {
                    gamepad,
                    button,
                    down,
                    t0_us,
                } => {
                    self.push_input_event(
                        t0_us,
                        EventKind::GamepadButton {
                            gamepad,
                            button,
                            down,
                        },
                    );
                }
            }
        }
        if !self.is_open() && !out.iter().any(|e| matches!(e, HostEvent::Close)) {
            out.push(HostEvent::Close);
        }
        out
    }

    /// Clear the Escape and WM_CLOSE latches when a host defers closing.
    pub fn cancel_close(&mut self) {
        self.closed = false;
        if let Some(ref mut inner) = self.inner {
            inner.cancel_close();
        }
        self.awaiting_dialog_frame = true;
    }

    pub fn is_open(&self) -> bool {
        !(self.closed
            || self
                .inner
                .as_ref()
                .is_some_and(DesktopWindow::close_requested))
    }

    pub fn present(&mut self, fb: &StudioFramebuffer) -> Result<(), String> {
        let (w, h) = self
            .inner
            .as_ref()
            .map_or((self.width, self.height), |win| (win.width(), win.height()));
        if fb.width() != w || fb.height() != h {
            return Err(format!(
                "framebuffer is {}x{} but window is {}x{}",
                fb.width(),
                fb.height(),
                w,
                h
            ));
        }

        if self.inner.is_some() {
            let fallback_mode = if cfg!(target_os = "linux") {
                PresenterMode::SdlSoftware
            } else {
                PresenterMode::GdiFallback
            };
            let mut presented_wgpu = false;
            if let Some(ref mut presenter) = self.surface_presenter {
                pack_rgba8_from_argb32(fb.pixels(), &mut self.rgba_scratch);
                match presenter.present_rgba8(&self.rgba_scratch, w as u32, h as u32) {
                    Ok(()) => {
                        presented_wgpu = true;
                    }
                    Err(err) => {
                        self.surface_presenter = None;
                        // Risk R9: once a Vulkan wgpu::Surface is attached to an SDL Linux
                        // window, switching to SDL_GetWindowSurface would attach competing
                        // buffers to the same wl_surface/X window; fail explicitly instead.
                        #[cfg(target_os = "linux")]
                        return Err(format!("wgpu surface present failed: {err}"));
                        #[cfg(not(target_os = "linux"))]
                        {
                            let _ = err;
                            self.presenter_mode = fallback_mode;
                        }
                    }
                }
            }

            if !presented_wgpu {
                self.presenter_mode = fallback_mode;
                let needed = w * h * 4;
                if self.bgra_scratch.len() != needed {
                    self.bgra_scratch.resize(needed, 0);
                }
                for (dst, &px) in self
                    .bgra_scratch
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(fb.pixels().iter())
                {
                    *dst = px.to_le_bytes();
                }
                if let Some(ref inner) = self.inner {
                    inner.present_bgra(&self.bgra_scratch, w, h)?;
                }
            }
        } else if let Some(ref mut offscreen) = self.offscreen_presenter {
            pack_rgba8_from_argb32(fb.pixels(), &mut self.rgba_scratch);
            offscreen
                .present_rgba8(&self.rgba_scratch, w as u32, h as u32)
                .map_err(|e| format!("offscreen present failed: {e}"))?;
        }

        if self.awaiting_dialog_frame {
            // Input may have arrived while the first confirmation frame was
            // being drawn. A discard must start after that frame was shown.
            if let Some(ref mut inner) = self.inner {
                let _ = inner.pump_events();
                inner.cancel_close();
            }
            self.left_dragging = false;
            self.right_dragging = false;
            self.middle_dragging = false;
            self.awaiting_dialog_frame = false;
        }

        if let Some(t0_us) = self.last_input_us.take() {
            let t1_us = self.clock().now_us();
            self.latency_recorder.record(t0_us, t1_us);
            self.last_present_latency_ms = Some((t1_us.saturating_sub(t0_us)) as f32 / 1000.0);
        }
        Ok(())
    }

    pub fn take_last_present_latency_ms(&mut self) -> Option<f32> {
        self.last_present_latency_ms.take()
    }
}

impl Drop for Win32Window {
    fn drop(&mut self) {
        // Drop wgpu::Surface / OffscreenPresenter before DesktopWindow destroys the native window.
        self.surface_presenter = None;
        self.offscreen_presenter = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{HostEvent, HostKey, text_capture_key, translate_key_down};

    fn key(vk: usize) -> HostKey {
        HostKey {
            vk,
            ..HostKey::default()
        }
    }

    #[test]
    fn held_enter_is_one_enter_during_text_entry() {
        let enter = HostKey {
            captured: true,
            ..key(0x0D)
        };
        assert_eq!(translate_key_down(enter), Some(HostEvent::TextEnter));
        let held = HostKey {
            repeat: true,
            ..enter
        };
        assert_eq!(translate_key_down(held), None);
        // Other editing keys still repeat.
        let backspace = HostKey { vk: 0x08, ..held };
        assert_eq!(
            translate_key_down(backspace),
            Some(HostEvent::TextBackspace)
        );
    }

    #[test]
    fn text_entry_sends_shortcuts_but_not_typing() {
        let typed = HostKey {
            captured: true,
            ..key(0x4B)
        };
        assert_eq!(translate_key_down(typed), None);
        let chord = HostKey {
            ctrl: true,
            ..typed
        };
        assert_eq!(translate_key_down(chord), Some(HostEvent::Key(chord)));
        // A modifier on its own is not a key press.
        assert_eq!(translate_key_down(key(0x11)), None);
    }

    #[test]
    fn escape_and_view_keys_are_fixed() {
        assert_eq!(translate_key_down(key(0x1B)), Some(HostEvent::Close));
        let captured = HostKey {
            captured: true,
            ..key(0x1B)
        };
        assert_eq!(translate_key_down(captured), Some(HostEvent::TextEscape));
        assert_eq!(
            translate_key_down(key(0x70)),
            Some(HostEvent::FunctionKey(1))
        );
    }

    #[test]
    fn text_capture_keeps_project_shortcuts() {
        assert_eq!(
            text_capture_key(0x53, true, true),
            Some(HostEvent::SaveProjectAs)
        );
        assert_eq!(
            text_capture_key(0x53, true, false),
            Some(HostEvent::DevSaveFile)
        );
        assert_eq!(
            text_capture_key(0x4F, true, false),
            Some(HostEvent::OpenProject)
        );
        assert_eq!(
            text_capture_key(0x4E, true, false),
            Some(HostEvent::NewProject)
        );
        assert_eq!(
            text_capture_key(0x75, false, false),
            Some(HostEvent::QuickSaveSession)
        );
        assert_eq!(
            text_capture_key(0x76, false, false),
            Some(HostEvent::QuickLoadSession)
        );
        // Plain letters are typed text, never shortcuts.
        assert_eq!(text_capture_key(0x53, false, false), None);
        assert_eq!(text_capture_key(0x4F, false, true), None);
    }
}

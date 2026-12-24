//! The interactive window, drawn by the GPU when there is one and by the CPU otherwise.
use super::super::{GAME_HEIGHT, GAME_WIDTH, PlayableGame};
use super::GameScene;
use crate::win32_game::{Placement, Win32GameWindow};
use gpu::scene::SceneWindow;
use gpu::{GpuError, NativeSurfaceTarget};
use std::str::FromStr;
use std::time::{Duration, Instant};
use window_input::desktop::NativeWindowHandle;

/// Which renderer draws interactive play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RendererChoice {
    /// The GPU, or the CPU when no usable GPU is found or it stops working.
    #[default]
    Auto,
    /// The GPU or an error.
    Gpu,
    Cpu,
}

impl FromStr for RendererChoice {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(Self::Auto),
            "gpu" => Ok(Self::Gpu),
            "cpu" => Ok(Self::Cpu),
            _ => Err(format!(
                "unknown renderer '{s}' (expected auto, gpu or cpu)"
            )),
        }
    }
}

/// A device that is lost again this soon after it was reopened is not coming back.
const RELAPSE: Duration = Duration::from_secs(30);

/// GPU time for one image, out of 16.7 ms at 60 Hz. Integrated graphics lower their clock until a
/// light frame takes about this long, so a smaller budget would cost sharpness and save nothing.
const BUDGET_MS: f64 = 12.0;

pub(in crate::play) struct Display {
    // Dropped first: its surface belongs to the window.
    gpu: Option<(SceneWindow, GameScene)>,
    pub(in crate::play) window: Win32GameWindow,
    pixels: Vec<u8>,
    choice: RendererChoice,
    reopened: Option<Instant>,
}

impl Display {
    pub(in crate::play) fn open(choice: RendererChoice) -> Result<Self, String> {
        let mut display = Self {
            gpu: None,
            window: open_window()?,
            pixels: Vec::new(),
            choice,
            reopened: None,
        };
        if choice != RendererChoice::Cpu
            && let Err(error) = display.open_gpu()
        {
            // Nothing was presented yet, so the CPU can go on in the same window.
            display.give_up(&error)?;
        }
        Ok(display)
    }

    fn open_gpu(&mut self) -> Result<(), GpuError> {
        let window = self
            .window
            .desktop()
            .ok_or_else(|| GpuError::InvalidInput("there is no window to draw into".into()))?;
        let target = match window.native_handle() {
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
        };
        let (w, h) = window
            .drawable_size()
            .unwrap_or((GAME_WIDTH as u32, GAME_HEIGHT as u32));
        // SAFETY: The handles come from a live window of this thread. `gpu` is dropped before
        // `window` in every path: on drop, in `give_up` and when a lost device is replaced.
        let mut scene = unsafe { SceneWindow::open(target, w, h)? };
        scene.renderer_mut().set_budget(BUDGET_MS);
        window.mark_gpu_surface_created();
        window.allow_resize();
        self.gpu = Some((scene, GameScene::default()));
        Ok(())
    }

    /// Falls back to the CPU, or fails when the GPU was asked for.
    fn give_up(&self, error: &GpuError) -> Result<(), String> {
        if self.choice == RendererChoice::Gpu {
            return Err(format!("the GPU renderer cannot run: {error}"));
        }
        eprintln!("broadsword_game: GPU renderer unavailable ({error}). Using the CPU renderer.");
        Ok(())
    }

    /// Shows the current state. While nothing of the window is visible the GPU draws nothing.
    pub(in crate::play) fn present(&mut self, game: &mut PlayableGame) -> Result<(), String> {
        let Some((scene, state)) = &mut self.gpu else {
            self.pixels.resize(GAME_WIDTH * GAME_HEIGHT * 4, 0);
            game.render_frame(&mut self.pixels, GAME_WIDTH, GAME_HEIGHT);
            return self
                .window
                .present_bgra(&self.pixels, GAME_WIDTH, GAME_HEIGHT);
        };
        let Some((w, h)) = self.window.desktop().and_then(|w| w.drawable_size()) else {
            return Ok(());
        };
        let drawn = state
            .sync(game, scene.renderer_mut())
            .and_then(|()| scene.render(&state.frame(game, (w, h), true), w, h));
        let Err(error) = drawn else {
            return Ok(());
        };

        self.gpu = None;
        if self.reopened.is_none_or(|at| at.elapsed() > RELAPSE) {
            self.reopened = Some(Instant::now());
            if self.open_gpu().is_ok() {
                return Ok(());
            }
        }
        self.give_up(&error)?;
        // A window that had a swapchain cannot take pixels from the CPU.
        self.window = open_window()?;
        Ok(())
    }
}

fn open_window() -> Result<Win32GameWindow, String> {
    Win32GameWindow::open(
        "Broadsword Game",
        GAME_WIDTH,
        GAME_HEIGHT,
        Placement::Normal,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_names_parse() {
        assert_eq!("auto".parse(), Ok(RendererChoice::Auto));
        assert_eq!("gpu".parse(), Ok(RendererChoice::Gpu));
        assert_eq!("cpu".parse(), Ok(RendererChoice::Cpu));
        assert!("GPU2".parse::<RendererChoice>().is_err());
    }
}

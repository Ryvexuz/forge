//! Shows windows with the graphics card.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use egui::{Color32, ViewportId};
use gpu::{GpuContextOptions, NativeSurfaceTarget, RenderSurface};
use window_input::desktop::NativeWindowHandle;
use window_input::ui_window::UiWindow;

use crate::app::Screens;
use crate::gpu_output::GpuOutput;
use crate::output::Tessellated;

/// All windows on one device, so they share textures and 3D views.
#[derive(Default)]
pub struct GpuScreens {
    // Before the output: a surface must not outlive its device.
    surfaces: HashMap<ViewportId, RenderSurface>,
    output: Option<Rc<RefCell<GpuOutput>>>,
    options: GpuContextOptions,
    /// Behind everything, seen while a window grows.
    pub background: Color32,
}

impl GpuScreens {
    pub fn new(options: GpuContextOptions) -> Self {
        Self {
            options,
            ..Self::default()
        }
    }

    /// The interface's renderer. It is there as soon as the runner is. Keep it
    /// to add 3D views; it is free while the interface runs.
    pub fn output(&self) -> Option<Rc<RefCell<GpuOutput>>> {
        self.output.clone()
    }
}

impl Screens for GpuScreens {
    fn open(&mut self, id: ViewportId, window: &UiWindow) -> Result<(), String> {
        let (width, height) = window.size();
        let (width, height) = (width.max(1), height.max(1));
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
        let known = self.output.as_ref().map(|o| o.borrow().context().clone());
        // SAFETY: the window is open on this thread, and the runner calls
        // `close` before it drops a window.
        let surface = unsafe {
            match known {
                Some(ctx) => RenderSurface::from_native_with_context(ctx, target, width, height),
                None => RenderSurface::from_native(target, self.options.clone(), width, height),
            }
        }
        .map_err(|e| e.to_string())?;
        match &self.output {
            Some(output) if output.borrow().format() != surface.format() => {
                return Err(format!(
                    "this window needs {:?}, the others {:?}",
                    surface.format(),
                    output.borrow().format()
                ));
            }
            Some(_) => {}
            None => {
                let output = GpuOutput::new(surface.context().clone(), surface.format());
                self.output = Some(Rc::new(RefCell::new(output)));
            }
        }
        self.surfaces.insert(id, surface);
        Ok(())
    }

    fn show(
        &mut self,
        id: ViewportId,
        _: &UiWindow,
        size: [u32; 2],
        frame: Tessellated,
    ) -> Result<bool, String> {
        let (Some(surface), Some(output)) = (self.surfaces.get_mut(&id), &self.output) else {
            frame.discard();
            return Err("the window was not opened".into());
        };
        let mut output = output.borrow_mut();
        let image = surface
            .resize(size[0], size[1])
            .and_then(|()| surface.acquire());
        let image = match image {
            Ok(Some(image)) => image,
            Ok(None) => {
                output.skip(frame);
                return Ok(false);
            }
            Err(error) => {
                output.skip(frame);
                return Err(error.to_string());
            }
        };
        let ctx = output.context().clone();
        let mut encoder = ctx.device.create_command_encoder(&Default::default());
        let view = image.texture.create_view(&Default::default());
        let first = output.draw(frame, &mut encoder, &view, size, Some(self.background));
        ctx.queue
            .submit(first.into_iter().chain([encoder.finish()]));
        ctx.queue.present(image);
        Ok(true)
    }

    fn skip(&mut self, frame: Tessellated) {
        match &self.output {
            Some(output) => output.borrow_mut().skip(frame),
            None => frame.discard(),
        }
    }

    fn close(&mut self, id: ViewportId) {
        self.surfaces.remove(&id);
    }
}

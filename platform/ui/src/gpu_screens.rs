//! Shows windows with the graphics card.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use egui::{Color32, ViewportId};
use gpu::{GpuContext, GpuContextOptions, NativeSurfaceTarget, RenderSurface, wgpu};
use window_input::desktop::NativeWindowHandle;
use window_input::ui_window::UiWindow;

use crate::app::Screens;
use crate::gpu_output::GpuOutput;
use crate::output::Tessellated;

type Rebuild = Box<dyn FnMut(&mut GpuOutput)>;

/// All windows on one device, so they share textures and 3D views.
#[derive(Default)]
pub struct GpuScreens {
    // Before the output: a surface must not outlive its device.
    surfaces: HashMap<ViewportId, RenderSurface>,
    output: Option<Rc<RefCell<GpuOutput>>>,
    options: GpuContextOptions,
    rebuild: Option<Rebuild>,
    /// Why the last attempt to get a new device failed half-way.
    broken: Option<String>,
    /// The window whose pictures wait for the screen: the one with the keyboard,
    /// or the last one that had it. It sets the pace for all.
    paced: Option<ViewportId>,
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

    /// Runs `rebuild` whenever the device was lost and a new one is there. The
    /// interface goes on by itself; 3D renderers have to be made again on
    /// [`GpuOutput::context`] and their pictures put back with
    /// [`GpuOutput::replace_view`], under the ids they had.
    pub fn on_new_device(&mut self, rebuild: impl FnMut(&mut GpuOutput) + 'static) {
        self.rebuild = Some(Box::new(rebuild));
    }

    fn surface(
        &self,
        window: &UiWindow,
        known: Option<Arc<GpuContext>>,
    ) -> Result<RenderSurface, String> {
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
        // SAFETY: the window is open on this thread, and the runner calls
        // `close` before it drops a window.
        unsafe {
            match known {
                Some(ctx) => RenderSurface::from_native_with_context(ctx, target, width, height),
                None => RenderSurface::from_native(target, self.options.clone(), width, height),
            }
        }
        .map_err(|e| e.to_string())
    }

    /// Opens surfaces on a new device, the first one choosing it.
    fn surfaces_on_new_device(
        &self,
        windows: &[(ViewportId, &UiWindow)],
    ) -> Result<HashMap<ViewportId, RenderSurface>, String> {
        let mut surfaces: HashMap<ViewportId, RenderSurface> = HashMap::new();
        let mut first: Option<(Arc<GpuContext>, wgpu::TextureFormat)> = None;
        for (id, window) in windows {
            let known = first.as_ref().map(|(ctx, _)| ctx.clone());
            let surface = self.surface(window, known)?;
            let (_, format) =
                first.get_or_insert_with(|| (surface.context().clone(), surface.format()));
            same_format(*format, surface.format())?;
            surfaces.insert(*id, surface);
        }
        Ok(surfaces)
    }
}

fn same_format(others: wgpu::TextureFormat, this: wgpu::TextureFormat) -> Result<(), String> {
    if others == this {
        Ok(())
    } else {
        Err(format!("this window needs {this:?}, the others {others:?}"))
    }
}

impl Screens for GpuScreens {
    fn open(&mut self, id: ViewportId, window: &UiWindow) -> Result<(), String> {
        let known = self.output.as_ref().map(|o| o.borrow().context().clone());
        let surface = self.surface(window, known)?;
        match &self.output {
            Some(output) => same_format(output.borrow().format(), surface.format())?,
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
        window: &UiWindow,
        size: [u32; 2],
        frame: Tessellated,
    ) -> Result<bool, String> {
        let known = self
            .paced
            .is_some_and(|paced| self.surfaces.contains_key(&paced));
        if window.has_focus() || !known {
            self.paced = Some(id);
        }
        let (Some(surface), Some(output)) = (self.surfaces.get_mut(&id), &self.output) else {
            frame.discard();
            return Err("the window was not opened".into());
        };
        let mut output = output.borrow_mut();
        if output.lost().is_some() {
            // The runner asks for a new device before the next frame.
            output.skip(frame);
            return Ok(false);
        }
        surface.set_waiting(self.paced == Some(id));
        let image = surface
            .resize(size[0], size[1])
            .and_then(|()| surface.acquire());
        let image = match image {
            Ok(Some(image)) => image,
            Ok(None) => {
                output.skip(frame);
                return Ok(false);
            }
            Err(_) if output.lost().is_some() => {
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

    fn lost(&self) -> Option<String> {
        let output = self.output.as_ref()?;
        self.broken.clone().or_else(|| output.borrow().lost())
    }

    fn restart(&mut self, windows: &[(ViewportId, &UiWindow)]) -> Result<(), String> {
        let Some(output) = self.output.clone() else {
            return Ok(());
        };
        // A window can have one swapchain at a time.
        self.surfaces.clear();
        match self.surfaces_on_new_device(windows) {
            Ok(surfaces) => self.surfaces = surfaces,
            Err(error) => {
                self.broken = Some(error.clone());
                return Err(error);
            }
        }
        self.broken = None;
        if let Some(surface) = self.surfaces.values().next() {
            let mut output = output.borrow_mut();
            output.renew(surface.context().clone(), surface.format());
            if let Some(rebuild) = &mut self.rebuild {
                rebuild(&mut output);
            }
        }
        Ok(())
    }
}

//! Renders into a native window.
use super::describe::{Frame, World};
use super::renderer::{Detail, SceneRenderer};
use crate::{GpuContextOptions, GpuError, NativeSurfaceTarget, RenderSurface};

/// A [`SceneRenderer`] on a vsynced window surface.
///
/// After [`GpuError::DeviceLost`] drop it and open another. A second failure in a row means the
/// GPU is not coming back.
pub struct SceneWindow {
    // The surface goes first: it borrows the window.
    surface: RenderSurface,
    renderer: SceneRenderer,
}

impl SceneWindow {
    /// Opens a hardware device that can present to `target`.
    ///
    /// # Safety
    /// The native display and window must be valid for this thread and outlive the returned value.
    pub unsafe fn open(
        target: NativeSurfaceTarget,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        let options = GpuContextOptions {
            require_hardware: true,
            ..Default::default()
        };
        // SAFETY: The caller guarantees that the handles are valid and outlive the surface.
        let surface = unsafe { RenderSurface::from_native(target, options, width, height)? };
        let ctx = surface.context().clone();
        let detail = Detail::suited_to(&ctx);
        let renderer = SceneRenderer::new(ctx, surface.format(), detail)?;
        Ok(Self { surface, renderer })
    }

    #[must_use]
    pub const fn renderer(&self) -> &SceneRenderer {
        &self.renderer
    }

    pub const fn renderer_mut(&mut self) -> &mut SceneRenderer {
        &mut self.renderer
    }

    /// Of the images that [`Self::render_with`] hands out.
    #[must_use]
    pub const fn format(&self) -> wgpu::TextureFormat {
        self.surface.format()
    }

    pub fn load(&mut self, world: &World) -> Result<(), GpuError> {
        self.renderer.load(world)
    }

    /// Draws `frame` at the window's current size and presents it, waiting for vsync when frames
    /// queue up. `false` means the compositor had no image to give and nothing was drawn.
    pub fn render(&mut self, frame: &Frame, width: u32, height: u32) -> Result<bool, GpuError> {
        self.render_with(frame, width, height, |_, _| Ok(()))
    }

    /// The same, with something drawn over the scene before it is presented. `over` gets the
    /// image and its size, and submits its own work.
    pub fn render_with(
        &mut self,
        frame: &Frame,
        width: u32,
        height: u32,
        over: impl FnOnce(&wgpu::TextureView, (u32, u32)) -> Result<(), GpuError>,
    ) -> Result<bool, GpuError> {
        if let Some(reason) = self.renderer.lost() {
            return Err(GpuError::DeviceLost(reason));
        }
        self.surface.resize(width, height)?;
        let Some(image) = self.surface.acquire()? else {
            return Ok(false);
        };
        let view = image.texture.create_view(&Default::default());
        let size = self.surface.size();
        self.renderer.render(frame, &view, size)?;
        over(&view, size)?;
        self.surface.context().queue.present(image);
        Ok(true)
    }
}

impl Drop for SceneWindow {
    fn drop(&mut self) {
        if self.renderer.lost().is_some() {
            // Closing a context waits for its device, which never answers once it is lost. Leaking
            // one handle keeps it open until the process ends.
            std::mem::forget(self.surface.context().clone());
        }
    }
}

//! Swapchain for renderers that draw straight into the window instead of uploading pixels.

use crate::presenter::{NativeSurfaceTarget, NoImage, acquired, choose_alpha_mode, validate_size};
use crate::{GpuContext, GpuContextOptions, GpuError};
use std::sync::Arc;

/// A vsynced window surface.
///
/// [`Self::from_native`] gives it a device of its own, which is deliberately not in the shared
/// cache: a host that has to recover from a lost device can drop this surface and open another
/// without meeting the lost device again. Further windows of the same host can use that device
/// through [`Self::from_native_with_context`].
pub struct RenderSurface {
    // Dropped before the context that created it.
    surface: wgpu::Surface<'static>,
    ctx: Arc<GpuContext>,
    config: wgpu::SurfaceConfiguration,
    /// The driver can replace a picture that waits for the screen.
    can_replace: bool,
}

impl RenderSurface {
    /// Opens a FIFO swapchain on an adapter that can present to `target`.
    ///
    /// # Safety
    /// The matching native display and window must be valid for this thread
    /// and remain live until the surface is dropped.
    pub unsafe fn from_native(
        target: NativeSurfaceTarget,
        options: GpuContextOptions,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        let (display, window) = target.raw()?;
        // SAFETY: The caller guarantees these handles' validity and lifetime.
        let (ctx, surface) = unsafe { GpuContext::new_with_surface(options, display, window)? };
        Self::configured(Arc::new(ctx), surface, width, height)
    }

    /// Opens a FIFO swapchain for another window on a device that is in use already.
    ///
    /// # Safety
    /// The matching native display and window must be valid for this thread
    /// and remain live until the surface is dropped.
    pub unsafe fn from_native_with_context(
        ctx: Arc<GpuContext>,
        target: NativeSurfaceTarget,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        let (raw_display_handle, raw_window_handle) = target.raw()?;
        let target = wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw_display_handle),
            raw_window_handle,
        };
        // SAFETY: The caller guarantees these handles' validity and lifetime.
        let surface = unsafe { ctx.instance.create_surface_unsafe(target) }
            .map_err(|e| GpuError::RequestDevice(format!("create_surface failed: {e}")))?;
        if !ctx.adapter.is_surface_supported(&surface) {
            return Err(GpuError::InvalidInput(format!(
                "adapter '{}' cannot present to this window",
                ctx.adapter_info.name
            )));
        }
        Self::configured(ctx, surface, width, height)
    }

    fn configured(
        ctx: Arc<GpuContext>,
        surface: wgpu::Surface<'static>,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        validate_size(&ctx, width, height)?;
        let caps = surface.get_capabilities(&ctx.adapter);
        // An unorm target keeps the display encoding in the renderer's hands. Eight bits per
        // channel is what the game's overlay is authored in.
        let format = caps
            .formats
            .iter()
            .copied()
            .filter(|format| {
                matches!(
                    format.remove_srgb_suffix(),
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
                )
            })
            .min_by_key(wgpu::TextureFormat::is_srgb)
            .ok_or_else(|| GpuError::InvalidInput("no 8-bit surface format".into()))?;
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width,
            height,
            // Every surface supports FIFO.
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: choose_alpha_mode(&caps.alpha_modes, cfg!(target_os = "linux"))?,
            view_formats: Vec::new(),
            desired_maximum_frame_latency: 2,
        };
        crate::configure_surface(&surface, &ctx.device, &config);
        Ok(Self {
            surface,
            ctx,
            config,
            can_replace: caps.present_modes.contains(&wgpu::PresentMode::Mailbox),
        })
    }

    #[must_use]
    pub fn context(&self) -> &Arc<GpuContext> {
        &self.ctx
    }

    #[must_use]
    pub const fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// Reconfigures the swapchain when the drawable size has changed.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), GpuError> {
        validate_size(&self.ctx, width, height)?;
        if self.size() != (width, height) {
            (self.config.width, self.config.height) = (width, height);
            crate::configure_surface(&self.surface, &self.ctx.device, &self.config);
        }
        Ok(())
    }

    /// Whether showing a picture waits for the screen. With several windows only one should wait,
    /// or each frame takes as many refreshes as there are windows. The others then replace a
    /// picture that was not shown yet, without tearing. Where the driver can not do that, they
    /// wait as well.
    pub fn set_waiting(&mut self, wait: bool) {
        let mode = if wait || !self.can_replace {
            wgpu::PresentMode::Fifo
        } else {
            wgpu::PresentMode::Mailbox
        };
        if self.config.present_mode != mode {
            self.config.present_mode = mode;
            self.surface.configure(&self.ctx.device, &self.config);
        }
    }

    /// Next image to draw into. `None` means the compositor had none to give, or the surface
    /// had to be rebuilt; the caller draws nothing and tries again on its next frame.
    pub fn acquire(&mut self) -> Result<Option<wgpu::SurfaceTexture>, GpuError> {
        match acquired(self.surface.get_current_texture()) {
            Ok(frame) => Ok(Some(frame)),
            Err(NoImage::Stale) => {
                crate::configure_surface(&self.surface, &self.ctx.device, &self.config);
                Ok(None)
            }
            Err(NoImage::NotNow) => Ok(None),
            Err(e) => Err(GpuError::BufferMap(format!(
                "surface acquire failed: {e:?}"
            ))),
        }
    }
}

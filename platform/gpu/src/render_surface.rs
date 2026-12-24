//! Swapchain for renderers that draw straight into the window instead of uploading pixels.

use crate::presenter::{NativeSurfaceTarget, choose_alpha_mode, validate_size};
use crate::{GpuContext, GpuContextOptions, GpuError};
use std::sync::Arc;

/// A vsynced window surface with its own device.
///
/// The device is deliberately not shared: a host that has to recover from a lost device can drop
/// this surface and open another without meeting the lost device in the shared cache.
pub struct RenderSurface {
    // Dropped before the context that created it.
    surface: wgpu::Surface<'static>,
    ctx: Arc<GpuContext>,
    config: wgpu::SurfaceConfiguration,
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
            width,
            height,
            // Every surface supports FIFO.
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: choose_alpha_mode(&caps.alpha_modes, cfg!(target_os = "linux"))?,
            view_formats: Vec::new(),
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&ctx.device, &config);
        Ok(Self {
            surface,
            ctx: Arc::new(ctx),
            config,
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
            self.surface.configure(&self.ctx.device, &self.config);
        }
        Ok(())
    }

    /// Next image to draw into. `None` means the compositor had none to give, or the surface
    /// had to be rebuilt; the caller draws nothing and tries again on its next frame.
    pub fn acquire(&mut self) -> Result<Option<wgpu::SurfaceTexture>, GpuError> {
        match self.surface.get_current_texture() {
            // Some compositors report every image as suboptimal. It still presents correctly,
            // and `resize` already follows the window.
            Ok(frame) => Ok(Some(frame)),
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.surface.configure(&self.ctx.device, &self.config);
                Ok(None)
            }
            Err(wgpu::SurfaceError::Timeout) => Ok(None),
            Err(e) => Err(GpuError::BufferMap(format!("surface acquire failed: {e}"))),
        }
    }
}

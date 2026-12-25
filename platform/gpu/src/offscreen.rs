//! Headless presentation using the same fullscreen blit as a window.

use std::sync::Arc;

use crate::presenter::{BlitPipeline, FrameReadback, validate_pixels, validate_size};
use crate::{GpuContext, GpuError};

/// Renders into an owned RGBA8 texture without creating a window or surface.
pub struct OffscreenPresenter {
    ctx: Arc<GpuContext>,
    blit: BlitPipeline,
    target: wgpu::Texture,
}

impl OffscreenPresenter {
    const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

    pub fn new(ctx: Arc<GpuContext>, width: u32, height: u32) -> Result<Self, GpuError> {
        validate_size(&ctx, width, height)?;
        let blit = BlitPipeline::new(&ctx.device, Self::FORMAT, width, height)?;
        let target = Self::create_target(&ctx.device, width, height);
        Ok(Self { ctx, blit, target })
    }

    #[must_use]
    pub fn context(&self) -> &Arc<GpuContext> {
        &self.ctx
    }

    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.ctx.adapter_info.name
    }

    fn create_target(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen-blit-target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: Self::FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }

    /// Uploads tightly packed pixels and resizes the render target if needed.
    pub fn present_rgba8(&mut self, rgba8: &[u8], width: u32, height: u32) -> Result<(), GpuError> {
        validate_pixels(rgba8, width, height)?;
        if width != self.target.width() || height != self.target.height() {
            validate_size(&self.ctx, width, height)?;
            self.blit.resize(&self.ctx.device, width, height);
            self.target = Self::create_target(&self.ctx.device, width, height);
        }
        let encoder = self.blit.draw(&self.ctx, rgba8, &self.target);
        crate::submit(&self.ctx.queue, Some(encoder.finish()));
        Ok(())
    }

    /// Copies the rendered pixels back to the CPU, stripping GPU row padding.
    pub fn read_back_rgba8(&mut self) -> Result<Vec<u8>, GpuError> {
        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("offscreen-frame-readback"),
            });
        let readback = FrameReadback::encode(&self.ctx, &mut encoder, &self.target)?;
        crate::submit(&self.ctx.queue, Some(encoder.finish()));
        readback.read(&self.ctx)
    }
}

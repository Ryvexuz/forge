//! Draws the interface with the graphics card, on the application's own device.
//!
//! A 3D view gets into a panel without a copy in one of two ways:
//!
//! - The view renders into a texture on the same device, and
//!   [`GpuOutput::add_view`] makes that texture usable as an image in the
//!   interface. This suits every renderer.
//! - A [`PaintCallback`] draws straight into the interface's own render pass.
//!   This suits overlays and simple scenes.

use std::convert::Infallible;
use std::sync::Arc;

use egui::epaint::ImageDelta;
use egui::{Color32, Rect, TextureId};
use egui_wgpu::{Renderer, RendererOptions};
use gpu::{GpuContext, wgpu};

use crate::output::{FrameData, Output, Tessellated};

pub use egui_wgpu::{
    Callback as PaintCallback, CallbackResources, CallbackTrait, ScreenDescriptor,
};
pub use gpu;

/// The interface's textures and pipelines on one device.
pub struct GpuOutput {
    ctx: Arc<GpuContext>,
    renderer: Renderer,
    format: wgpu::TextureFormat,
}

impl GpuOutput {
    /// `format` is that of the pictures it draws into. Take one without `Srgb`
    /// in its name if there is one: the interface blends stored values.
    pub fn new(ctx: Arc<GpuContext>, format: wgpu::TextureFormat) -> Self {
        let options = RendererOptions {
            // Noise would blur flat colours and thin lines.
            dithering: false,
            ..RendererOptions::default()
        };
        let renderer = Renderer::new(&ctx.device, format, options);
        Self {
            ctx,
            renderer,
            format,
        }
    }

    pub fn context(&self) -> &Arc<GpuContext> {
        &self.ctx
    }

    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// Makes a picture on the same device usable as an image. The texture has
    /// to hold colours the way a screen takes them, such as `Rgba8Unorm` after
    /// tone mapping, and allow `TEXTURE_BINDING`.
    pub fn add_view(&mut self, view: &wgpu::TextureView) -> TextureId {
        let filter = wgpu::FilterMode::Linear;
        self.renderer
            .register_native_texture(&self.ctx.device, view, filter)
    }

    /// Puts another picture in the place of an earlier one, for example after
    /// its panel changed size.
    pub fn replace_view(&mut self, id: TextureId, view: &wgpu::TextureView) {
        let filter = wgpu::FilterMode::Linear;
        self.renderer
            .update_egui_texture_from_wgpu_texture(&self.ctx.device, view, filter, id);
    }

    /// Call when nothing shows the picture any more.
    pub fn remove_view(&mut self, id: TextureId) {
        self.renderer.free_texture(&id);
    }

    /// What paint callbacks keep between frames, such as pipelines.
    pub fn callback_resources(&mut self) -> &mut CallbackResources {
        &mut self.renderer.callback_resources
    }

    /// Adds a frame to `encoder`, over a plain `background` or over what is in
    /// the target already. Submit the returned buffers before the encoder.
    pub fn draw(
        &mut self,
        frame: Tessellated,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        background: Option<Color32>,
    ) -> Vec<wgpu::CommandBuffer> {
        let mut pass = Pass {
            output: self,
            encoder,
            target,
            background,
            buffers: Vec::new(),
        };
        let Ok(()) = frame.draw(&mut pass, size);
        pass.buffers
    }

    /// Takes over a frame's textures when there is nothing to draw it into.
    pub fn skip(&mut self, frame: Tessellated) {
        let Ok(()) = frame.textures_only(&mut Textures(self));
    }
}

/// A shape for [`CallbackTrait`] drawing, to add to a painter.
pub fn paint_callback(rect: Rect, callback: impl CallbackTrait + 'static) -> egui::Shape {
    egui::Shape::Callback(PaintCallback::new_paint_callback(rect, callback))
}

struct Pass<'a> {
    output: &'a mut GpuOutput,
    encoder: &'a mut wgpu::CommandEncoder,
    target: &'a wgpu::TextureView,
    background: Option<Color32>,
    buffers: Vec<wgpu::CommandBuffer>,
}

impl Output for Pass<'_> {
    type Error = Infallible;

    fn set_texture(&mut self, id: TextureId, delta: &ImageDelta) -> Result<(), Infallible> {
        Textures(self.output).set_texture(id, delta)
    }

    fn draw(&mut self, frame: &FrameData<'_>) -> Result<(), Infallible> {
        let GpuOutput {
            ctx,
            renderer,
            format,
        } = &mut *self.output;
        let screen = ScreenDescriptor {
            size_in_pixels: frame.size,
            pixels_per_point: frame.pixels_per_point,
        };
        self.buffers = renderer.update_buffers(
            &ctx.device,
            &ctx.queue,
            self.encoder,
            frame.primitives,
            &screen,
        );
        let load = match self.background {
            Some(color) => wgpu::LoadOp::Clear(clear_color(color, format.is_srgb())),
            None => wgpu::LoadOp::Load,
        };
        let pass = self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("interface"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: self.target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        renderer.render(&mut pass.forget_lifetime(), frame.primitives, &screen);
        Ok(())
    }

    fn free_texture(&mut self, id: TextureId) {
        Textures(self.output).free_texture(id);
    }
}

struct Textures<'a>(&'a mut GpuOutput);

impl Output for Textures<'_> {
    type Error = Infallible;

    fn set_texture(&mut self, id: TextureId, delta: &ImageDelta) -> Result<(), Infallible> {
        let GpuOutput { ctx, renderer, .. } = &mut *self.0;
        renderer.update_texture(&ctx.device, &ctx.queue, id, delta);
        Ok(())
    }

    fn draw(&mut self, _: &FrameData<'_>) -> Result<(), Infallible> {
        Ok(())
    }

    fn free_texture(&mut self, id: TextureId) {
        self.0.renderer.free_texture(&id);
    }
}

fn clear_color(color: Color32, linear: bool) -> wgpu::Color {
    let [r, g, b, _] = color.to_array().map(|value| {
        let value = f32::from(value) / 255.0;
        f64::from(if linear {
            crate::controls::color::to_linear(value)
        } else {
            value
        })
    });
    wgpu::Color { r, g, b, a: 1.0 }
}

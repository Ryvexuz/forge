//! Draws the interface with the graphics card, on the application's own device.
//!
//! A 3D view gets into a panel without a copy in one of two ways:
//!
//! - The view renders into a texture on the same device, and
//!   [`GpuOutput::add_view`] makes that texture usable as an image in the
//!   interface. This suits every renderer.
//! - A [`PaintCallback`] draws straight into the interface's own render pass.
//!   This suits overlays and simple scenes.
//!
//! Graphics cards can fail while Studio runs: a driver update, a crash in
//! another program, a laptop waking up. [`GpuOutput::renew`] moves the interface
//! to a new device. It keeps a copy of the interface's own textures for that.
//! Views belong to the application, so it draws them again; see
//! [`crate::gpu_screens::GpuScreens::on_new_device`].

use std::collections::{BTreeSet, HashMap};
use std::convert::Infallible;
use std::sync::Arc;

use egui::epaint::textures::TextureOptions;
use egui::epaint::{ColorImage, ImageData, ImageDelta};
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
    /// What the interface's own textures hold, for the next device.
    images: HashMap<TextureId, (Arc<ColorImage>, TextureOptions)>,
    /// How many views were ever added, and which are still in use.
    views_added: u64,
    views: BTreeSet<u64>,
    generation: u64,
}

fn new_renderer(ctx: &GpuContext, format: wgpu::TextureFormat) -> Renderer {
    let options = RendererOptions {
        // Noise would blur flat colours and thin lines.
        dithering: false,
        ..RendererOptions::default()
    };
    Renderer::new(&ctx.device, format, options)
}

impl GpuOutput {
    /// `format` is that of the pictures it draws into. Take one without `Srgb`
    /// in its name if there is one: the interface blends stored values.
    pub fn new(ctx: Arc<GpuContext>, format: wgpu::TextureFormat) -> Self {
        let renderer = new_renderer(&ctx, format);
        Self {
            ctx,
            renderer,
            format,
            images: HashMap::new(),
            views_added: 0,
            views: BTreeSet::new(),
            generation: 0,
        }
    }

    /// Goes on with a new device after the old one was lost. The interface's
    /// own textures are there again. Views keep their ids and are empty until
    /// [`Self::replace_view`] fills them; callback resources are gone.
    pub fn renew(&mut self, ctx: Arc<GpuContext>, format: wgpu::TextureFormat) {
        let mut renderer = new_renderer(&ctx, format);
        for (&id, (image, options)) in &self.images {
            let whole = ImageDelta::full(image.clone(), *options);
            renderer.update_texture(&ctx.device, &ctx.queue, id, &whole);
        }
        if self.views_added > 0 {
            let empty = ctx
                .device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("view that was lost"),
                    size: wgpu::Extent3d::default(),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default());
            // The renderer counts ids up, so this hands out the same ones.
            for number in 0..self.views_added {
                let id = renderer.register_native_texture(
                    &ctx.device,
                    &empty,
                    wgpu::FilterMode::Linear,
                );
                if !self.views.contains(&number) {
                    renderer.free_texture(&id);
                }
            }
        }
        if self.ctx.lost().is_some() {
            // Closing a context waits for its device, which may never answer
            // once it is lost. This keeps it open until the process ends.
            std::mem::forget(self.ctx.clone());
        }
        self.renderer = renderer;
        self.ctx = ctx;
        self.format = format;
        self.generation += 1;
    }

    /// Goes up with every new device. Code that keeps pipelines or textures
    /// can compare it instead of asking for a call.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Why nothing can be drawn any more, if that is so.
    pub fn lost(&self) -> Option<String> {
        // wgpu reports some losses only when it is asked for news.
        let _ = self.ctx.device.poll(wgpu::PollType::Poll);
        self.ctx.lost()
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
        let id = self
            .renderer
            .register_native_texture(&self.ctx.device, view, filter);
        self.views.insert(self.views_added);
        self.views_added += 1;
        id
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
        if let TextureId::User(number) = id {
            self.views.remove(&number);
        }
        self.renderer.free_texture(&id);
    }

    /// What paint callbacks keep between frames, such as pipelines.
    pub fn callback_resources(&mut self) -> &mut CallbackResources {
        &mut self.renderer.callback_resources
    }

    /// Adds a frame to `encoder`, over a plain `background` or over what is in
    /// the target already. Submit the returned buffers before the encoder.
    /// On a lost device it only remembers the frame's textures.
    pub fn draw(
        &mut self,
        frame: Tessellated,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        background: Option<Color32>,
    ) -> Vec<wgpu::CommandBuffer> {
        if self.lost().is_some() {
            self.skip(frame);
            return Vec::new();
        }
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
            ..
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
        let GpuOutput {
            ctx,
            renderer,
            images,
            ..
        } = &mut *self.0;
        keep_copy(images, id, delta);
        if ctx.lost().is_none() {
            renderer.update_texture(&ctx.device, &ctx.queue, id, delta);
        }
        Ok(())
    }

    fn draw(&mut self, _: &FrameData<'_>) -> Result<(), Infallible> {
        Ok(())
    }

    fn free_texture(&mut self, id: TextureId) {
        self.0.images.remove(&id);
        self.0.renderer.free_texture(&id);
    }
}

/// Shares whole images with the interface and copies only what changes later.
fn keep_copy(
    images: &mut HashMap<TextureId, (Arc<ColorImage>, TextureOptions)>,
    id: TextureId,
    delta: &ImageDelta,
) {
    let ImageData::Color(part) = &delta.image;
    match (delta.pos, images.get_mut(&id)) {
        (Some([left, top]), Some((whole, _))) => {
            let whole = Arc::make_mut(whole);
            let across = whole.width();
            let width = part.width();
            for (row, pixels) in part.pixels().chunks_exact(width.max(1)).enumerate() {
                let to = (top + row) * across + left;
                whole.pixels_mut()[to..to + width].copy_from_slice(pixels);
            }
        }
        _ => {
            images.insert(id, (part.clone(), delta.options));
        }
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

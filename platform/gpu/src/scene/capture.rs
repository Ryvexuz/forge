//! Renders to memory: tests, thumbnails, tools and headless hosts.
use super::describe::{Frame, World};
use super::renderer::{Detail, SceneRenderer};
use crate::{GpuContext, GpuContextOptions, GpuError, shared_context_with};
use std::sync::{Arc, mpsc};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// An sRGB image, top row first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl CapturedImage {
    /// Red, green and blue of one pixel. Panics outside the image.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        assert!(
            x < self.width && y < self.height,
            "{x},{y} is outside the image"
        );
        let at = (y as usize * self.width as usize + x as usize) * 4;
        [self.rgba[at], self.rgba[at + 1], self.rgba[at + 2]]
    }
}

struct Target {
    size: (u32, u32),
    texture: wgpu::Texture,
    readback: wgpu::Buffer,
    pitch: u32,
}

/// A [`SceneRenderer`] with a texture to draw into and a way to read it back.
pub struct SceneCapture {
    renderer: SceneRenderer,
    target: Option<Target>,
}

impl SceneCapture {
    /// Opens the shared device, on a hardware adapter unless `WGPU_ADAPTER_NAME` names another.
    pub fn new() -> Result<Self, GpuError> {
        let ctx = shared_context_with(GpuContextOptions::default())?;
        Self::with_context(ctx, Detail::Full)
    }

    pub fn with_context(ctx: Arc<GpuContext>, detail: Detail) -> Result<Self, GpuError> {
        let mut renderer = SceneRenderer::new(ctx, FORMAT, detail)?;
        renderer.set_wait_for_shaders(true);
        renderer.set_stills(true);
        Ok(Self {
            renderer,
            target: None,
        })
    }

    #[must_use]
    pub const fn renderer(&self) -> &SceneRenderer {
        &self.renderer
    }

    pub const fn renderer_mut(&mut self) -> &mut SceneRenderer {
        &mut self.renderer
    }

    /// Of the images that [`Self::capture_with`] hands out.
    #[must_use]
    pub const fn format(&self) -> wgpu::TextureFormat {
        FORMAT
    }

    pub fn load(&mut self, world: &World) -> Result<(), GpuError> {
        self.renderer.load(world)
    }

    /// Draws without reading back, for measuring.
    pub fn draw(&mut self, frame: &Frame, width: u32, height: u32) -> Result<(), GpuError> {
        let limit = self.renderer.context().limits.max_texture_dimension_2d;
        if width == 0 || height == 0 || width.max(height) > limit {
            return Err(GpuError::InvalidInput(format!(
                "cannot capture {width}x{height} pixels"
            )));
        }
        if self
            .target
            .as_ref()
            .is_none_or(|t| t.size != (width, height))
        {
            let device = &self.renderer.context().device;
            // Rows of a texture copy start at multiples of 256 bytes.
            let pitch = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            self.target = Some(Target {
                size: (width, height),
                texture: device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("capture"),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                }),
                readback: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("capture"),
                    size: u64::from(pitch) * u64::from(height),
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                pitch,
            });
        }
        let Some(target) = &self.target else {
            return Ok(());
        };
        let view = target.texture.create_view(&Default::default());
        self.renderer.render(frame, &view, (width, height))
    }

    /// Draws `frame` and waits for the pixels.
    pub fn capture(
        &mut self,
        frame: &Frame,
        width: u32,
        height: u32,
    ) -> Result<CapturedImage, GpuError> {
        self.capture_with(frame, width, height, |_, _| Ok(()))
    }

    /// The same, with something drawn over the scene, as in [`super::SceneWindow::render_with`].
    pub fn capture_with(
        &mut self,
        frame: &Frame,
        width: u32,
        height: u32,
        over: impl FnOnce(&wgpu::TextureView, (u32, u32)) -> Result<(), GpuError>,
    ) -> Result<CapturedImage, GpuError> {
        self.draw(frame, width, height)?;
        let ctx = self.renderer.context();
        let Some(target) = &self.target else {
            return Err(GpuError::InvalidInput("nothing was drawn".into()));
        };
        over(
            &target.texture.create_view(&Default::default()),
            target.size,
        )?;
        let mut encoder = ctx.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &target.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(target.pitch),
                    rows_per_image: None,
                },
            },
            target.texture.size(),
        );
        crate::submit(&ctx.queue, Some(encoder.finish()));
        let (sender, receiver) = mpsc::channel();
        target
            .readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                // The receiver only goes away together with this call.
                let _ = sender.send(result);
            });
        crate::wait_idle(&ctx.device);
        // Another thread that asks the device at the same moment can be the one that runs the callback,
        // so it may still be under way here.
        match receiver.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(GpuError::BufferMap(e.to_string())),
            Err(e) => return Err(GpuError::BufferMap(e.to_string())),
        }
        let rgba = {
            let bytes = target
                .readback
                .slice(..)
                .get_mapped_range()
                .expect("the buffer is mapped");
            let rows = bytes.chunks_exact(target.pitch as usize);
            rows.flat_map(|row| &row[..width as usize * 4])
                .copied()
                .collect()
        };
        target.readback.unmap();
        Ok(CapturedImage {
            width,
            height,
            rgba,
        })
    }
}

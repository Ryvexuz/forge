//! A picture that something else draws, for a place in the interface.

use egui::TextureId;
use gpu::wgpu;

use crate::gpu_output::GpuOutput;

struct Texture {
    view: wgpu::TextureView,
    size: [u32; 2],
    id: TextureId,
}

/// A texture that is drawn into and then shown as an image. It keeps its id
/// when its size changes.
#[derive(Default)]
pub struct Picture {
    texture: Option<Texture>,
}

impl Picture {
    /// `None` until there is a texture.
    pub fn id(&self) -> Option<TextureId> {
        self.texture.as_ref().map(|texture| texture.id)
    }

    /// What to draw into for a picture of `size` pixels.
    pub fn view(
        &mut self,
        output: &mut GpuOutput,
        size: [u32; 2],
        label: &str,
    ) -> &wgpu::TextureView {
        let old = self.texture.take();
        let id = old.as_ref().map(|old| old.id);
        if let Some(old) = old.filter(|old| old.size == size) {
            return &self.texture.insert(old).view;
        }
        let texture = (output.context().device).create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: output.format(),
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let id = match id {
            Some(id) => {
                output.replace_view(id, &view);
                id
            }
            None => output.add_view(&view),
        };
        &self.texture.insert(Texture { view, size, id }).view
    }

    /// The device was lost: the id stays, the texture behind it is gone.
    pub fn renew(&mut self) {
        if let Some(texture) = &mut self.texture {
            texture.size = [0, 0];
        }
    }

    /// Let go of the texture. Call this before it is dropped, unless the
    /// output goes, too.
    pub fn close(&mut self, output: &mut GpuOutput) {
        if let Some(texture) = self.texture.take() {
            output.remove_view(texture.id);
        }
    }
}

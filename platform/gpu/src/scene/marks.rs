//! Lines, grids and outlines over the finished picture.
use super::light::View;
use super::pipelines::{Each, Layouts, MASK, MarkPipelines, SAMPLES, Sampling, Task};
use super::renderer::{Stream, bind, color_target, extent, texture};
use super::{Grid, Line, Outline, Vec3, dot, sub};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, bytes_of};

/// `Mark` in marks.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
struct Packed {
    screen: [f32; 4],
    color: [f32; 4],
    style: [f32; 4],
    at: [f32; 4],
    across: [f32; 4],
    along: [f32; 4],
}

/// What marks read and draw to.
pub(super) struct Canvas<'a> {
    pub globals: &'a wgpu::Buffer,
    pub depth: &'a wgpu::TextureView,
    /// Stands in for a mask where there is none.
    pub nothing: &'a wgpu::TextureView,
    pub sampler: &'a wgpu::Sampler,
    pub target: &'a wgpu::TextureView,
    pub size: (u32, u32),
}

/// Room for the shape of what gets an outline.
pub(super) struct Mask {
    samples: wgpu::TextureView,
    whole: wgpu::TextureView,
}

impl Mask {
    pub(super) fn new(device: &wgpu::Device, (width, height): (u32, u32)) -> Self {
        let make = |label, samples, usage| {
            let made = device.create_texture(&wgpu::TextureDescriptor {
                sample_count: samples,
                usage: usage | wgpu::TextureUsages::RENDER_ATTACHMENT,
                ..texture(label, extent(width, height, 1), MASK, 1)
            });
            made.create_view(&Default::default())
        };
        Self {
            samples: make("shape samples", SAMPLES, wgpu::TextureUsages::empty()),
            whole: make("shape", 1, wgpu::TextureUsages::TEXTURE_BINDING),
        }
    }

    /// Starts to draw a shape against the depth of the scene, if that has as many samples.
    pub(super) fn begin<'a>(
        &self,
        encoder: &'a mut wgpu::CommandEncoder,
        depth: Option<&wgpu::TextureView>,
    ) -> wgpu::RenderPass<'a> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("shape"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.samples,
                depth_slice: None,
                resolve_target: Some(&self.whole),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: depth.map(|view| wgpu::RenderPassDepthStencilAttachment {
                view,
                depth_ops: None,
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
    }
}

/// Pixels from left, top, width and height that hold all of these spheres, with `border` pixels
/// around them. `None` when they are out of view.
pub(super) fn covered(
    view: &View,
    (width, height): (u32, u32),
    border: f32,
    spheres: impl Iterator<Item = (Vec3, f32)>,
) -> Option<[u32; 4]> {
    let mut low = [f32::INFINITY; 2];
    let mut high = [f32::NEG_INFINITY; 2];
    for (center, radius) in spheres {
        if !view.sees(center, radius) {
            continue;
        }
        let rel = sub(center, view.eye);
        let z = dot(rel, view.forward);
        for (k, (axis, turn)) in [(view.right, 1.0), (view.up, -1.0)].into_iter().enumerate() {
            let at = dot(rel, axis) * turn;
            let (from, to) = (at - radius, at + radius);
            // The box around the sphere is widest at its near or its far side.
            let [near, far] = if view.parallel {
                [1.0; 2]
            } else {
                [z - radius, z + radius]
            };
            if near <= view.near {
                (low[k], high[k]) = (-1.0, 1.0);
                continue;
            }
            low[k] = low[k].min((from / near).min(from / far) / view.tan[k]);
            high[k] = high[k].max((to / near).max(to / far) / view.tan[k]);
        }
    }
    let size = [width, height];
    let edge = |v: f32, k: usize| (v * 0.5 + 0.5) * size[k] as f32;
    let from = [0, 1].map(|k| (edge(low[k], k) - border).clamp(0.0, size[k] as f32) as u32);
    let to = [0, 1].map(|k| {
        (edge(high[k], k) + border)
            .clamp(0.0, size[k] as f32)
            .ceil() as u32
    });
    (from[0] < to[0] && from[1] < to[1])
        .then(|| [from[0], from[1], to[0] - from[0], to[1] - from[1]])
}

/// Draws the marks of a frame.
pub(super) struct Marks {
    /// Made with the first mark.
    pipelines: Each<MarkPipelines>,
    format: wgpu::TextureFormat,
    lines: Stream,
    /// One for each kind of mark in a frame.
    settings: Vec<wgpu::Buffer>,
}

impl Marks {
    pub(super) fn new(format: wgpu::TextureFormat) -> Self {
        Self {
            pipelines: Each::default(),
            format,
            lines: Stream::new("lines"),
            settings: Vec::new(),
        }
    }

    pub(super) const fn set_sampling(&mut self, sampling: Sampling) {
        self.pipelines.set(sampling);
    }

    /// Makes what pictures with the other `sampling` need, if there have been any marks.
    pub(super) fn other(
        &self,
        device: &wgpu::Device,
        layouts: &Layouts,
        sampling: Sampling,
    ) -> Option<Task> {
        let (device, layouts, format) = (device.clone(), layouts.clone(), self.format);
        let make = move |sampling| MarkPipelines::new(&device, &layouts, format, sampling);
        let used = self.pipelines.is_used();
        used.then(|| self.pipelines.job(sampling, make)).flatten()
    }

    /// Uploads one set of settings and binds it.
    fn setting(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        canvas: &Canvas,
        slot: usize,
        mut mark: Packed,
        mask: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        while self.settings.len() <= slot {
            self.settings
                .push(ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("mark"),
                    size: size_of::<Packed>() as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
        }
        let (width, height) = (canvas.size.0 as f32, canvas.size.1 as f32);
        mark.screen = [width, height, 1.0 / width, 1.0 / height];
        ctx.queue
            .write_buffer(&self.settings[slot], 0, bytes_of(&mark));
        use wgpu::BindingResource::{Sampler, TextureView};
        bind(
            &ctx.device,
            "mark",
            &layouts.mark[self.pipelines.sampling() as usize],
            &[
                canvas.globals.as_entire_binding(),
                TextureView(canvas.depth),
                self.settings[slot].as_entire_binding(),
                TextureView(mask),
                Sampler(canvas.sampler),
            ],
        )
    }

    /// Draws the grid, and the lines over it.
    pub(super) fn draw(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        encoder: &mut wgpu::CommandEncoder,
        canvas: &Canvas,
        (grid, lines): (Option<&Grid>, &[Line]),
        timestamp_writes: Option<wgpu::RenderPassTimestampWrites>,
    ) {
        let packed = grid.map_or_else(Packed::default, |grid| {
            let ([x, y, z], [ax, ay, az]) = (grid.at, grid.across);
            let [bx, by, bz] = grid.along;
            Packed {
                color: grid.color,
                style: [grid.width, grid.behind, 0.0, 0.0],
                at: [x, y, z, 0.0],
                across: [ax, ay, az, 1.0 / grid.cell],
                along: [bx, by, bz, 0.0],
                ..Packed::default()
            }
        });
        let group = self.setting(ctx, layouts, canvas, 0, packed, canvas.nothing);
        self.lines.write(ctx, lines);
        let format = self.format;
        let pipelines = self
            .pipelines
            .need(|sampling| MarkPipelines::new(&ctx.device, layouts, format, sampling));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("lines"),
            color_attachments: &[Some(color_target(canvas.target, wgpu::LoadOp::Load))],
            depth_stencil_attachment: None,
            timestamp_writes,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &group, &[]);
        if grid.is_some() {
            pass.set_pipeline(&pipelines.grid);
            pass.draw(0..3, 0..1);
        }
        if let (Some(buffer), false) = (&self.lines.buffer, lines.is_empty()) {
            pass.set_pipeline(&pipelines.lines);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..4, 0..lines.len() as u32);
        }
    }
}

impl Marks {
    /// Draws an outline around what is in `mask`, within `area`. Slots count from one.
    pub(super) fn outline(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        encoder: &mut wgpu::CommandEncoder,
        canvas: &Canvas,
        (slot, outline, mask, area): (usize, &Outline, &Mask, [u32; 4]),
        timestamp_writes: Option<wgpu::RenderPassTimestampWrites>,
    ) {
        let packed = Packed {
            color: outline.color,
            style: [outline.width.clamp(0.5, 8.0), outline.behind, 0.0, 0.0],
            ..Packed::default()
        };
        let group = self.setting(ctx, layouts, canvas, slot, packed, &mask.whole);
        let format = self.format;
        let pipelines = self
            .pipelines
            .need(|sampling| MarkPipelines::new(&ctx.device, layouts, format, sampling));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("outline"),
            color_attachments: &[Some(color_target(canvas.target, wgpu::LoadOp::Load))],
            depth_stencil_attachment: None,
            timestamp_writes,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let [x, y, width, height] = area;
        pass.set_scissor_rect(x, y, width, height);
        pass.set_pipeline(&pipelines.outline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covered_pixels_hold_a_sphere() {
        let camera = crate::scene::Camera::look_at([0.0, 0.0, 10.0], [0.0; 3], 1.0);
        let view = View::new(&camera, 2.0);
        let at = |x: f32, y: f32| covered(&view, (400, 200), 0.0, [([x, y, 0.0], 1.0)].into_iter());
        let [x, y, width, height] = at(0.0, 0.0).unwrap();
        // 200 pixels show 2 tan(0.5) at one metre, and the sphere fills 2 / 9 at its near side.
        let expected = 200.0 / (2.0 * 0.5_f32.tan()) * 2.0 / 9.0;
        assert!((width as f32 - expected).abs() < 3.0 && width == height);
        assert!(x + width / 2 == 200 && y + height / 2 == 100);
        let [_, y, _, height] = at(0.0, 4.0).unwrap();
        assert!(y + height < 60, "up is towards the top: {y} {height}");
        assert_eq!(at(40.0, 0.0), None);
        let inside = covered(&view, (400, 200), 3.0, [([0.0, 0.0, 9.5], 1.0)].into_iter());
        assert_eq!(inside, Some([0, 0, 400, 200]));
    }

    #[test]
    fn the_shader_has_the_same_layout() {
        let source = super::super::pipelines::source(Sampling::Four, "marks");
        let module = wgpu::naga::front::wgsl::parse_str(&source).expect("marks");
        let span = module.types.iter().find_map(|(_, t)| match &t.inner {
            wgpu::naga::TypeInner::Struct { span, .. } if t.name.as_deref() == Some("Mark") => {
                Some(*span as usize)
            }
            _ => None,
        });
        assert_eq!(span, Some(size_of::<Packed>()));
    }
}

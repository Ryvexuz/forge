//! What stands around in the mirror of smooth surfaces. Shaders look for it in the picture, see
//! `mirrors.wgsl`. This keeps what they walk along and what they find there: how near everything is,
//! and the last picture.
use super::light::View;
use super::pipelines::{DISTANCE, Layouts, ModelPipelines, Pipelines};
use super::renderer::{bind, color_target, extent, texture};
use super::temporal::around;
use super::timing::{Part, Stamps};
use super::{dot, sub};
use crate::GpuContext;

/// Each has half the sides of the one before. As many as nearest.wgsl makes.
pub(super) const LEVELS: u32 = 6;
/// Rougher surfaces than this show no more than the light around, as with Unreal's Lumen.
pub(super) const ROUGHEST: f32 = 0.4;
/// Metres and cosine of the turn from one picture to the next. After more than that what was seen then
/// says little about what is seen now.
const JUMP_M: f32 = 2.0;
const JUMP_TURN: f32 = 0.8;

pub(super) struct Mirrors {
    pub nearest: wgpu::TextureView,
    parts: wgpu::BindGroup,
    groups: [u32; 2],
    last: wgpu::Texture,
    pub seen: wgpu::TextureView,
    first: wgpu::TextureView,
    /// Reads the finished picture, for each of the textures where it may be.
    finished: Vec<wgpu::BindGroup>,
    /// Where the last picture was taken from.
    then: Option<View>,
}

/// Where the picture from `last` shows what is around the eye of `view`, if it still shows much of the same.
pub(super) fn seen_from(last: &View, view: &View) -> Option<[f32; 16]> {
    let way = sub(view.eye, last.eye);
    let near = dot(way, way) < JUMP_M * JUMP_M && dot(view.forward, last.forward) > JUMP_TURN;
    (near && !view.parallel && !last.parallel).then(|| around(last, view.eye))
}

impl Mirrors {
    /// `inner` is the size of the scene, and `finished` reads its picture as
    /// [`Layouts::bloom`] has it.
    pub(super) fn new(
        ctx: &GpuContext,
        layouts: &Layouts,
        inner: (u32, u32),
        (distance, finished): (&wgpu::TextureView, Vec<wgpu::BindGroup>),
        globals: &wgpu::Buffer,
        light: wgpu::TextureFormat,
    ) -> Self {
        use wgpu::BindingResource::TextureView;
        let device = &ctx.device;
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let (width, height) = (inner.0.div_ceil(2), inner.1.div_ceil(2));
        // Every texel of a level then has four in the one before.
        let whole = 1 << (LEVELS - 1);
        let size = extent(
            width.next_multiple_of(whole),
            height.next_multiple_of(whole),
            1,
        );
        let stack = device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            ..texture("nearest", size, DISTANCE, LEVELS)
        });
        let level = |of: &wgpu::Texture, level| {
            of.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        let levels: Vec<_> = (0..LEVELS).map(|i| level(&stack, i)).collect();
        let mut parts = vec![TextureView(distance)];
        parts.extend(levels.iter().map(TextureView));
        parts.push(globals.as_entire_binding());
        let last = device.create_texture(&wgpu::TextureDescriptor {
            usage,
            ..texture(
                "last picture",
                extent(width, height, 1),
                light,
                LEVELS.min(width.max(height).ilog2() + 1),
            )
        });
        Self {
            nearest: stack.create_view(&Default::default()),
            parts: bind(device, "nearest", &layouts.nearest, &parts),
            groups: [size.width, size.height].map(|side| side / whole),
            seen: last.create_view(&Default::default()),
            first: level(&last, 0),
            last,
            finished,
            then: None,
        }
    }

    /// The last picture is of no use.
    pub(super) fn forget(&mut self) {
        self.then = None;
    }

    /// Remembers where this picture is taken from. Returns where the last one, if it is of use, shows
    /// what is around the eye.
    pub(super) fn turn(&mut self, view: &View) -> Option<[f32; 16]> {
        seen_from(&self.then.replace(*view)?, view)
    }

    /// Finds how near everything is. The distances must be there.
    pub(super) fn measure(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        pipelines: &Pipelines,
        stamps: Stamps,
    ) {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("nearest"),
            timestamp_writes: stamps.compute(Part::Occlusion),
        });
        pass.set_pipeline(&pipelines.nearest);
        pass.set_bind_group(0, &self.parts, &[]);
        pass.dispatch_workgroups(self.groups[0], self.groups[1], 1);
    }

    /// Keeps a finished picture for the next one. `turn` says where it is.
    pub(super) fn keep(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        turn: usize,
        (ctx, layouts): (&GpuContext, &Layouts),
        pipelines: &ModelPipelines,
        stamps: Stamps,
    ) {
        let times = stamps.pass(Part::Resolve);
        fill(
            encoder,
            pipelines.half(),
            &self.finished[turn],
            &self.first,
            times,
        );
        pipelines.halve(ctx, layouts, encoder, &self.last);
    }
}

fn fill(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    from: &wgpu::BindGroup,
    to: &wgpu::TextureView,
    times: Option<wgpu::RenderPassTimestampWrites>,
) {
    let clear = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("mirrors"),
        color_attachments: &[Some(color_target(to, clear))],
        timestamp_writes: times,
        ..Default::default()
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, from, &[]);
    pass.draw(0..3, 0..1);
}

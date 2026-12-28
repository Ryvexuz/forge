//! What smooth surfaces mirror of things that the picture does not show: a ray for each of their pixels, at half the
//! size of the picture.
//!
//! A pass draws how those surfaces lie, see `fs_glance` in model.wgsl. Where decals make other things smooth, such as
//! puddles on the ground, glance_decals.wgsl finds them by the depth of the picture. For each of its pixels glance_ask.wgsl follows
//! the depth of the picture, which costs little, and lists those where that finds nothing. They get a ray through the
//! triangles that bounced light knows too, but with pictures on them. On what is a little rough each ray goes another
//! way, and glance_soften.wgsl puts those of neighbours together. The scene pass then only looks up what was found.
use super::super::pipelines::{HDR, Hunter, Sampling, glance_decals, layout, module, ray_module};
use super::super::renderer::{bind, depth_target, extent, texture};
use super::super::timing::{Part, Stamps};
use super::storage;
use crate::GpuContext;
use std::sync::Arc;
use std::thread::JoinHandle;
use wgpu::BindingResource::TextureView as Shown;

/// As in glance_told.wgsl.
pub(in crate::scene) const WISHES: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Uint;
/// Bytes of a pixel in the list.
const ASKED: u64 = 16;
/// Groups, one, one, and how many pixels there are in the list.
const NOBODY: [u32; 4] = [0, 1, 1, 0];

struct Pipelines {
    decals: wgpu::RenderPipeline,
    ask: wgpu::ComputePipeline,
    glance: wgpu::ComputePipeline,
    soften: wgpu::ComputePipeline,
}

/// What all pictures share.
pub(super) struct Works {
    pipelines: Option<Pipelines>,
    making: Option<JoinHandle<Pipelines>>,
    ask_layout: wgpu::BindGroupLayout,
    glance_layout: wgpu::BindGroupLayout,
    soften_layout: wgpu::BindGroupLayout,
    order: wgpu::Buffer,
    counted: wgpu::Buffer,
}

/// What one size of picture needs.
pub(in crate::scene) struct Glances {
    pub wishes: wgpu::TextureView,
    pub light: wgpu::TextureView,
    depth: wgpu::TextureView,
    /// What each ray has met.
    found: wgpu::TextureView,
    asked: wgpu::Buffer,
    ask: wgpu::BindGroup,
    soften: wgpu::BindGroup,
    groups: [u32; 2],
}

impl Works {
    pub(super) fn new(
        ctx: &Arc<GpuContext>,
        [frame, rays]: [&wgpu::BindGroupLayout; 2],
        hunter: Hunter,
    ) -> Self {
        let device = &ctx.device;
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let read = buffer(wgpu::BufferBindingType::Storage { read_only: true });
        let write = buffer(wgpu::BufferBindingType::Storage { read_only: false });
        let image = |sample_type, view_dimension| wgpu::BindingType::Texture {
            sample_type,
            view_dimension,
            multisampled: false,
        };
        let flat = wgpu::TextureViewDimension::D2;
        let wishes = image(wgpu::TextureSampleType::Uint, flat);
        let filtered = wgpu::TextureSampleType::Float { filterable: true };
        let out = wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: HDR,
            view_dimension: flat,
        };
        let compute = wgpu::ShaderStages::COMPUTE;
        let ask_layout = layout(
            device,
            "glances asked for",
            compute,
            &[wishes, out, write, write],
        );
        let plain = image(wgpu::TextureSampleType::Float { filterable: false }, flat);
        let soften_layout = layout(device, "glances softened", compute, &[wishes, out, plain]);
        let types = [
            wishes,
            out,
            read,
            read,
            image(filtered, wgpu::TextureViewDimension::D2Array),
            buffer(wgpu::BufferBindingType::Uniform),
        ];
        let glance_layout = layout(device, "glances", compute, &types);
        let making = {
            let (ctx, frame, rays) = (ctx.clone(), frame.clone(), rays.clone());
            let (asks, glances) = (ask_layout.clone(), glance_layout.clone());
            let softened = soften_layout.clone();
            let work = move || {
                let device = &ctx.device;
                let ask = module(device, Sampling::Four, "glance ask");
                let glance = ray_module(device, hunter, "glance");
                let soften = module(device, Sampling::Four, "glance soften");
                let groups = [&frame, &rays, &glances];
                Pipelines {
                    decals: glance_decals(device, &frame),
                    ask: super::pipeline(device, &ask, "cs_ask", &[&frame, &asks]),
                    glance: super::pipeline(device, &glance, "cs_glance", &groups),
                    soften: super::pipeline(device, &soften, "cs_soften", &[&frame, &softened]),
                }
            };
            threads::spawn_beside("glances", work).expect("a thread for shaders")
        };
        let numbers = |label, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size_of_val(&NOBODY) as u64,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        use wgpu::BufferUsages as Usage;
        Self {
            pipelines: None,
            making: Some(making),
            ask_layout,
            glance_layout,
            soften_layout,
            order: numbers(
                "order of glances",
                Usage::STORAGE | Usage::INDIRECT | Usage::COPY_SRC,
            ),
            counted: numbers("count of glances", Usage::UNIFORM),
        }
    }

    pub(super) fn is_ready(&mut self, waits: bool) -> bool {
        let is_made = |m: &JoinHandle<Pipelines>| waits || m.is_finished();
        if self.making.as_ref().is_some_and(is_made)
            && let Some(making) = self.making.take()
        {
            // A panic in there is a mistake in a shader, which the device has reported already.
            self.pipelines = making.join().ok();
        }
        self.pipelines.is_some()
    }

    /// Finds decals that are smooth, in the pass that [`Glances::draw`] began.
    pub(super) fn draw_decals(&self, pass: &mut wgpu::RenderPass, frame: &wgpu::BindGroup) {
        if let Some(pipelines) = &self.pipelines {
            pass.set_pipeline(&pipelines.decals);
            pass.set_bind_group(0, frame, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    /// Room for pictures of half the size, for `size` pixels in all of them.
    pub(super) fn room(&self, device: &wgpu::Device, size: wgpu::Extent3d) -> Glances {
        use wgpu::TextureUsages as Usage;
        let make = |label, format, usage| {
            let made = device.create_texture(&wgpu::TextureDescriptor {
                usage,
                ..texture(label, extent(size.width, size.height, 1), format, 1)
            });
            made.create_view(&Default::default())
        };
        let wishes = make(
            "smooth surfaces",
            WISHES,
            Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING,
        );
        let light = make(
            "what is mirrored",
            HDR,
            Usage::STORAGE_BINDING | Usage::TEXTURE_BINDING,
        );
        let found = make(
            "what rays of mirrors met",
            HDR,
            Usage::STORAGE_BINDING | Usage::TEXTURE_BINDING,
        );
        let depth = make(
            "depth of smooth surfaces",
            super::super::pipelines::DEPTH,
            Usage::RENDER_ATTACHMENT,
        );
        // There has to be room for all, as anything may fill the picture.
        let pixels = u64::from(size.width) * u64::from(size.height);
        let asked = storage(device, "pixels that glance", pixels * ASKED);
        let what = [
            Shown(&wishes),
            Shown(&found),
            asked.as_entire_binding(),
            self.order.as_entire_binding(),
        ];
        let softened = [Shown(&wishes), Shown(&light), Shown(&found)];
        Glances {
            soften: bind(device, "glances softened", &self.soften_layout, &softened),
            ask: bind(device, "glances asked for", &self.ask_layout, &what),
            groups: [size.width.div_ceil(8), size.height.div_ceil(8)],
            wishes,
            light,
            depth,
            found,
            asked,
        }
    }

    /// Finds what the surfaces mirror that are in `glances` now. `frame` has the depth of the picture and the last one.
    pub(super) fn run(
        &self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        (frame, rays): (&wgpu::BindGroup, &wgpu::BindGroup),
        glances: &Glances,
        (skins, swatches): (&wgpu::Buffer, &wgpu::TextureView),
        stamps: Stamps,
    ) {
        let Some(pipelines) = &self.pipelines else {
            return;
        };
        ctx.queue
            .write_buffer(&self.order, 0, bytemuck::bytes_of(&NOBODY));
        let begin = |encoder: &mut wgpu::CommandEncoder, label| {
            let pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(label),
                timestamp_writes: stamps.compute(Part::Mirrors),
            });
            pass.forget_lifetime()
        };
        let mut pass = begin(encoder, "glances asked for");
        pass.set_pipeline(&pipelines.ask);
        pass.set_bind_group(0, frame, &[]);
        pass.set_bind_group(1, &glances.ask, &[]);
        pass.dispatch_workgroups(glances.groups[0], glances.groups[1], 1);
        drop(pass);
        encoder.copy_buffer_to_buffer(&self.order, 0, &self.counted, 0, self.counted.size());
        let what = [
            Shown(&glances.wishes),
            Shown(&glances.found),
            glances.asked.as_entire_binding(),
            skins.as_entire_binding(),
            Shown(swatches),
            self.counted.as_entire_binding(),
        ];
        let with = bind(&ctx.device, "glances", &self.glance_layout, &what);
        let mut pass = begin(encoder, "glances");
        pass.set_pipeline(&pipelines.glance);
        pass.set_bind_group(0, frame, &[]);
        pass.set_bind_group(1, rays, &[]);
        pass.set_bind_group(2, &with, &[]);
        pass.dispatch_workgroups_indirect(&self.order, 0);
        drop(pass);
        let mut pass = begin(encoder, "glances softened");
        pass.set_pipeline(&pipelines.soften);
        pass.set_bind_group(0, frame, &[]);
        pass.set_bind_group(1, &glances.soften, &[]);
        pass.dispatch_workgroups(glances.groups[0], glances.groups[1], 1);
    }
}

impl Glances {
    /// The pass that draws how smooth surfaces lie.
    pub(in crate::scene) fn draw<'a>(
        &self,
        encoder: &'a mut wgpu::CommandEncoder,
        stamps: Stamps,
    ) -> wgpu::RenderPass<'a> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("smooth surfaces"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.wishes,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(depth_target(&self.depth, Some(0.0), false)),
            timestamp_writes: stamps.pass(Part::Mirrors),
            occlusion_query_set: None,
            multiview_mask: None,
        })
    }
}

impl Drop for Works {
    /// The driver must not be at work when the device goes.
    fn drop(&mut self) {
        if let Some(making) = self.making.take() {
            let _ = making.join();
        }
    }
}

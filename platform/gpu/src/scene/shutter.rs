//! Smears what moves while a shutter is open, see shutter.wgsl.
use super::focus::{bound, seen, step};
use super::pipelines::{HDR, Sampling, module};
use super::renderer::{color_target, extent, texture};
use super::timing::{Part, Stamps};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, bytes_of};

/// Pixels of the ways along a tile, as in shutter.wgsl.
const TILE: u32 = 32;
/// The longest way to each side as a share of the height of the picture.
const MOST: f32 = 0.03;

/// As in shutter.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Packed {
    share: f32,
    most: f32,
    size: [f32; 2],
}

/// The ways of all pixels, the longest in tiles and those around, and what comes out, for pictures and ways of these sizes.
struct Room {
    sizes: [(u32, u32); 2],
    ways: wgpu::TextureView,
    tiles: [wgpu::TextureView; 2],
    smeared: wgpu::TextureView,
}

pub(super) struct Shutter {
    steps: [wgpu::ComputePipeline; 3],
    smear: wgpu::RenderPipeline,
    light: wgpu::TextureFormat,
    rule: wgpu::Buffer,
    linear: wgpu::Sampler,
    room: Option<Room>,
}

/// A picture, and what tells how the things in it moved since the last one.
#[derive(Clone, Copy)]
pub(super) struct Moving<'a> {
    pub picture: &'a wgpu::TextureView,
    pub depth: &'a wgpu::TextureView,
    /// From moved.wgsl, or a single texel.
    pub movers: &'a wgpu::TextureView,
    /// Of the picture, and of the other two.
    pub sizes: [(u32, u32); 2],
    pub light: wgpu::TextureFormat,
}

impl Shutter {
    fn new(device: &wgpu::Device, light: wgpu::TextureFormat) -> Self {
        let module = module(device, Sampling::One, "shutter");
        Self {
            steps: ["cs_ways", "cs_longest", "cs_around"].map(|entry| step(device, &module, entry)),
            smear: seen(device, &module, "fs_smear", light),
            light,
            rule: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("shutter"),
                size: size_of::<Packed>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            linear: device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            room: None,
        }
    }
}

impl Room {
    fn new(device: &wgpu::Device, moving: &Moving) -> Self {
        use wgpu::TextureUsages as Usage;
        let make = |label, (width, height), format, usage| {
            let made = device.create_texture(&wgpu::TextureDescriptor {
                usage: usage | Usage::TEXTURE_BINDING,
                ..texture(label, extent(width, height, 1), format, 1)
            });
            made.create_view(&Default::default())
        };
        let [size, (width, height)] = moving.sizes;
        let tiles = (width.div_ceil(TILE), height.div_ceil(TILE));
        Self {
            sizes: moving.sizes,
            ways: make("own ways", (width, height), HDR, Usage::STORAGE_BINDING),
            tiles: ["ways in tiles", "ways around"]
                .map(|label| make(label, tiles, HDR, Usage::STORAGE_BINDING)),
            smeared: make("smeared", size, moving.light, Usage::RENDER_ATTACHMENT),
        }
    }
}

/// Gives the picture as if the shutter was open for this share of the time since the last one.
pub(super) fn smeared(
    shutter: &mut Option<Shutter>,
    ctx: &GpuContext,
    encoder: &mut wgpu::CommandEncoder,
    moving: Moving,
    (open, globals): (f32, &wgpu::Buffer),
    stamps: Stamps,
) -> wgpu::TextureView {
    use wgpu::BindingResource::{Sampler, TextureView};
    let device = &ctx.device;
    if shutter.as_ref().is_some_and(|s| s.light != moving.light) {
        *shutter = None;
    }
    let shutter = shutter.get_or_insert_with(|| Shutter::new(device, moving.light));
    if (shutter.room.as_ref()).is_some_and(|room| room.sizes != moving.sizes) {
        shutter.room = None;
    }
    let made = || Room::new(device, &moving);
    let room = shutter.room.get_or_insert_with(made);
    let [(width, height), (across, down)] = moving.sizes;
    // No longer than a tile, or it would reach beyond those around.
    let tile = (TILE * height) as f32 / down as f32;
    let rule = Packed {
        share: 0.5 * open.clamp(0.0, 1.0),
        most: (MOST * height as f32).min(tile),
        size: [width as f32, height as f32],
    };
    ctx.queue.write_buffer(&shutter.rule, 0, bytes_of(&rule));
    let rule = shutter.rule.as_entire_binding();
    let [tiles, around] = &room.tiles;
    let (picture, ways) = (TextureView(moving.picture), TextureView(&room.ways));
    let groups: [&[_]; 3] = [
        &[
            (0, globals.as_entire_binding()),
            (1, rule.clone()),
            (6, ways.clone()),
            (7, TextureView(moving.depth)),
            (8, TextureView(moving.movers)),
        ],
        &[(3, ways.clone()), (6, TextureView(tiles))],
        &[(4, TextureView(tiles)), (6, TextureView(around))],
    ];
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("shutter"),
            timestamp_writes: stamps.compute(Part::Shutter),
        });
        for ((step, what), pixels) in shutter.steps.iter().zip(groups).zip([1, TILE, TILE]) {
            pass.set_pipeline(step);
            pass.set_bind_group(0, &bound(device, &step.get_bind_group_layout(0), what), &[]);
            let [x, y] = [across, down].map(|side| side.div_ceil(pixels).div_ceil(8));
            pass.dispatch_workgroups(x, y, 1);
        }
    }
    let what = [
        (0, globals.as_entire_binding()),
        (1, rule),
        (2, picture),
        (3, ways),
        (4, TextureView(around)),
        (5, Sampler(&shutter.linear)),
    ];
    let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("shutter"),
        color_attachments: &[Some(color_target(&room.smeared, clear))],
        timestamp_writes: stamps.pass(Part::Shutter),
        ..Default::default()
    });
    pass.set_pipeline(&shutter.smear);
    let layout = shutter.smear.get_bind_group_layout(0);
    pass.set_bind_group(0, &bound(device, &layout, &what), &[]);
    pass.draw(0..3, 0..1);
    room.smeared.clone()
}

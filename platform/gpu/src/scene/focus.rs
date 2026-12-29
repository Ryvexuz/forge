//! Blurs what is not where the lens focuses, see focus.wgsl.
use super::Focus;
use super::light::View;
use super::pipelines::{HDR, Sampling, module};
use super::renderer::{color_target, extent, texture};
use super::timing::{Part, Stamps};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, bytes_of};

/// The largest disc as a share of the height of the picture. Larger ones would show between the points that
/// they are gathered from.
const MOST: f32 = 0.04;
/// Pixels of the picture along a tile, as in focus.wgsl.
const TILE: u32 = 16;
/// How high the sensor of a camera with a full frame is, in metres.
const SENSOR_M: f32 = 0.024;

/// As in focus.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
struct Packed {
    near: f32,
    far: f32,
    most: f32,
    blades: f32,
}

impl Packed {
    fn new(focus: &Focus, view: &View, height: u32) -> Self {
        // The lens that shows as much with such a sensor, and how wide it is open.
        let length = 0.5 * SENSOR_M / view.tan[1];
        let open = length / focus.stop.max(0.1);
        // Seen from the other side of the opening, things move across the picture by this much for each
        // unit of one over their distance.
        let radius = 0.5 * height as f32 * open / (2.0 * view.tan[1]);
        Self {
            near: radius / view.near,
            far: radius / focus.distance.max(view.near),
            most: MOST * height as f32,
            blades: focus.blades as f32,
        }
    }
}

/// Where the parts are kept, for one size of picture.
struct Room {
    size: (u32, u32),
    /// Colours and radii at half the size.
    small: wgpu::TextureView,
    /// The largest radii in each tile, and in those around as well.
    tiles: [wgpu::TextureView; 2],
    /// What is gathered behind the focus and before it.
    gathered: [wgpu::TextureView; 2],
    joined: wgpu::TextureView,
}

pub(super) struct Lens {
    /// Halve, tiles, spread and gather.
    steps: [wgpu::ComputePipeline; 4],
    join: wgpu::RenderPipeline,
    sampling: Sampling,
    light: wgpu::TextureFormat,
    rule: wgpu::Buffer,
    linear: wgpu::Sampler,
    room: Option<Room>,
}

/// The picture that a lens is put before.
#[derive(Clone, Copy)]
pub(super) struct Sharp<'a> {
    pub color: &'a wgpu::TextureView,
    pub depth: &'a wgpu::TextureView,
    pub size: (u32, u32),
    pub sampling: Sampling,
    pub light: wgpu::TextureFormat,
}

impl Lens {
    fn new(device: &wgpu::Device, light: wgpu::TextureFormat, sampling: Sampling) -> Self {
        let module = module(device, sampling, "focus");
        let steps = ["cs_halve", "cs_tiles", "cs_spread", "cs_gather"];
        let steps = steps.map(|entry| step(device, &module, entry));
        let join = seen(device, &module, "fs_join", light);
        Self {
            steps,
            join,
            sampling,
            light,
            rule: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("focus"),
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

    /// Whether it is made for such a picture.
    fn fits(&self, sharp: &Sharp) -> bool {
        self.sampling == sharp.sampling && self.light == sharp.light
    }
}

/// A compute shader that says by itself what it reads.
pub(super) fn step(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    entry: &str,
) -> wgpu::ComputePipeline {
    crate::compute_pipeline(
        device,
        &wgpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout: None,
            module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            cache: None,
        },
    )
}

/// The same for one that fills a picture.
pub(super) fn seen(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    entry: &str,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    crate::render_pipeline(
        device,
        &wgpu::RenderPipelineDescriptor {
            label: Some(entry),
            layout: None,
            vertex: wgpu::VertexState {
                module,
                entry_point: Some("vs_full"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            multiview_mask: None,
            cache: None,
        },
    )
}

/// What such a shader reads, by number.
pub(super) fn bound(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    all: &[(u32, wgpu::BindingResource)],
) -> wgpu::BindGroup {
    let entry = |one: &(u32, _)| wgpu::BindGroupEntry {
        binding: one.0,
        resource: wgpu::BindingResource::clone(&one.1),
    };
    let entries: Vec<_> = all.iter().map(entry).collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &entries,
    })
}

impl Room {
    fn new(device: &wgpu::Device, size: (u32, u32), light: wgpu::TextureFormat) -> Self {
        use wgpu::TextureUsages as Usage;
        let make = |label, by: u32, format, usage| {
            let whole = extent(size.0.div_ceil(by), size.1.div_ceil(by), 1);
            let made = device.create_texture(&wgpu::TextureDescriptor {
                usage: usage | Usage::TEXTURE_BINDING,
                ..texture(label, whole, format, 1)
            });
            made.create_view(&Default::default())
        };
        let part = |label, by| make(label, by, HDR, Usage::STORAGE_BINDING);
        Self {
            size,
            small: part("out of focus", 2),
            tiles: ["discs", "discs around"].map(|label| part(label, TILE)),
            gathered: ["behind the focus", "before the focus"].map(|label| part(label, 2)),
            joined: make("focused", 1, light, Usage::RENDER_ATTACHMENT),
        }
    }
}

/// Gives the picture as such a lens shows it. The globals of the frame are in `globals`.
pub(super) fn focused(
    lens: &mut Option<Lens>,
    ctx: &GpuContext,
    encoder: &mut wgpu::CommandEncoder,
    sharp: Sharp,
    (focus, view, globals): (&Focus, &View, &wgpu::Buffer),
    stamps: Stamps,
) -> wgpu::TextureView {
    use wgpu::BindingResource::{Sampler, TextureView};
    let device = &ctx.device;
    if lens.as_ref().is_some_and(|lens| !lens.fits(&sharp)) {
        *lens = None;
    }
    let lens = lens.get_or_insert_with(|| Lens::new(device, sharp.light, sharp.sampling));
    if lens
        .room
        .as_ref()
        .is_some_and(|room| room.size != sharp.size)
    {
        lens.room = None;
    }
    let made = || Room::new(device, sharp.size, sharp.light);
    let room = lens.room.get_or_insert_with(made);
    let rule = Packed::new(focus, view, sharp.size.1);
    ctx.queue.write_buffer(&lens.rule, 0, bytes_of(&rule));

    let (globals, rule) = (globals.as_entire_binding(), lens.rule.as_entire_binding());
    let [tiles, spread] = &room.tiles;
    let [behind, before] = &room.gathered;
    let (small, color, depth) = (&room.small, sharp.color, sharp.depth);
    let groups: [(&[_], u32); 4] = [
        (
            &[
                (2, rule.clone()),
                (3, TextureView(color)),
                (4, TextureView(depth)),
                (10, TextureView(small)),
            ],
            2,
        ),
        (&[(5, TextureView(small)), (10, TextureView(tiles))], TILE),
        (
            &[
                (2, rule.clone()),
                (6, TextureView(tiles)),
                (10, TextureView(spread)),
            ],
            TILE,
        ),
        (
            &[
                (0, globals.clone()),
                (2, rule.clone()),
                (5, TextureView(small)),
                (6, TextureView(spread)),
                (10, TextureView(behind)),
                (11, TextureView(before)),
            ],
            2,
        ),
    ];
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("focus"),
            timestamp_writes: stamps.compute(Part::Focus),
        });
        for (step, (what, by)) in lens.steps.iter().zip(groups) {
            pass.set_pipeline(step);
            pass.set_bind_group(0, &bound(device, &step.get_bind_group_layout(0), what), &[]);
            let [x, y] = [sharp.size.0, sharp.size.1].map(|side| side.div_ceil(by).div_ceil(8));
            pass.dispatch_workgroups(x, y, 1);
        }
    }
    let what = [
        (0, globals),
        (2, rule),
        (3, TextureView(color)),
        (4, TextureView(depth)),
        (7, TextureView(behind)),
        (8, TextureView(before)),
        (9, Sampler(&lens.linear)),
    ];
    let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("focus"),
        color_attachments: &[Some(color_target(&room.joined, clear))],
        timestamp_writes: stamps.pass(Part::Focus),
        ..Default::default()
    });
    pass.set_pipeline(&lens.join);
    pass.set_bind_group(
        0,
        &bound(device, &lens.join.get_bind_group_layout(0), &what),
        &[],
    );
    pass.draw(0..3, 0..1);
    room.joined.clone()
}

#[cfg(test)]
mod tests {
    use super::super::Camera;
    use super::*;

    #[test]
    fn discs_are_as_large_as_those_of_a_real_lens() {
        // A 50 mm lens on a full frame, opened to f/2 and focused at 4 metres.
        let up = 2.0 * (0.012_f32 / 0.05).atan();
        let camera = Camera::look_at([0.0; 3], [0.0, 0.0, -1.0], up);
        let view = View::new(&camera, 1.5);
        let focus = Focus {
            distance: 4.0,
            stop: 2.0,
            blades: 0,
        };
        let rule = Packed::new(&focus, &view, 1080);
        let radius = |away: f32| rule.far - rule.near * view.near / away;
        assert!(radius(4.0).abs() < 1e-3);
        // Thin lens: 25 mm * |d - s| / d * f / (s - f), on 24 mm. At this distance the last part is f / s
        // within 1.3 %.
        for away in [1.5, 2.5, 8.0, 100.0_f32] {
            let real = 0.025 * (away - 4.0) / away * 0.05 / 3.95 / 0.024 * 1080.0 * 0.5;
            let own = radius(away);
            assert!(
                (own - real).abs() < 0.02 * real.abs(),
                "{away}: {own} {real}"
            );
        }
    }
}

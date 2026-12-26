//! Exposure that follows how bright the picture is, as a whole and around each place, see eyes_tiles.wgsl.
use super::pipelines::{HDR, Sampling, layout, source};
use super::renderer::{bind, extent, texture};
use super::timing::{Part, Stamps};
use super::{Adapt, Post};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, bytes_of};

/// Tiles across and down the picture, and steps of brightness, as in eyes_tiles.wgsl.
const GRID: [u32; 3] = [32, 18, 32];
/// A picture that comes later than this after the one before starts anew.
const PAUSE_S: f32 = 1.0;

/// As `Rule` in eyes_adapt.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Rule {
    share: f32,
    stops: [f32; 2],
    step: f32,
    speeds: [f32; 2],
    /// One when alpha says how much of a pixel there is.
    covers: f32,
    pad: f32,
}

struct Works {
    layouts: [wgpu::BindGroupLayout; 3],
    pipelines: [wgpu::ComputePipeline; 3],
    rule: wgpu::Buffer,
    counts: wgpu::Buffer,
    tiles: wgpu::TextureView,
    linear: wgpu::Sampler,
    then: Option<f32>,
}

pub(super) struct Eyes {
    works: Option<Works>,
    /// What presenting reads: stops of exposure, and how bright it is around each place.
    pub state: wgpu::Buffer,
    pub around: wgpu::TextureView,
}

fn grid(device: &wgpu::Device, label: &'static str) -> wgpu::TextureView {
    let made = device.create_texture(&wgpu::TextureDescriptor {
        dimension: wgpu::TextureDimension::D3,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
        ..texture(label, extent(GRID[0], GRID[1], GRID[2]), HDR, 1)
    });
    made.create_view(&Default::default())
}

fn storage(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    })
}

/// Whether a picture needs any of this.
pub(super) fn wanted(post: &Post) -> bool {
    post.adapt.is_some() || post.even != [0.0; 2]
}

impl Eyes {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        Self {
            works: None,
            state: storage(device, "eyes", 16),
            around: grid(device, "brightness around"),
        }
    }

    /// The next picture starts anew.
    pub(super) fn forget(&mut self) {
        if let Some(works) = &mut self.works {
            works.then = None;
        }
    }

    /// Looks at a finished picture of the scene, `time` in seconds. `covers` says that its alpha is how
    /// much of each pixel there is.
    pub(super) fn look(
        &mut self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        (scene, covers): (&wgpu::TextureView, bool),
        (post, time): (&Post, f32),
        stamps: Stamps,
    ) {
        use wgpu::BindingResource::TextureView;
        let device = &ctx.device;
        let works = self.works.get_or_insert_with(|| Works::new(device));
        let adapt = post.adapt.unwrap_or(Adapt {
            share: 0.0,
            ..Adapt::default()
        });
        let step = (works.then.replace(time)).map(|then| time - then);
        let rule = Rule {
            share: adapt.share,
            stops: adapt.stops,
            step: step
                .filter(|step| (0.0..PAUSE_S).contains(step))
                .unwrap_or(-1.0),
            speeds: adapt.speeds,
            covers: f32::from(u8::from(covers)),
            pad: 0.0,
        };
        ctx.queue.write_buffer(&works.rule, 0, bytes_of(&rule));
        let [first, second, third] = &works.layouts;
        let tiles = [
            TextureView(scene),
            works.counts.as_entire_binding(),
            TextureView(&works.tiles),
            works.rule.as_entire_binding(),
            wgpu::BindingResource::Sampler(&works.linear),
        ];
        let soften = [TextureView(&self.around), TextureView(&works.tiles)];
        let adapt = [
            works.rule.as_entire_binding(),
            works.counts.as_entire_binding(),
            self.state.as_entire_binding(),
        ];
        let groups = [
            bind(device, "tiles", first, &tiles),
            bind(device, "soften", second, &soften),
            bind(device, "adapt", third, &adapt),
        ];
        let [across, down, deep] = GRID;
        let rounds = [
            [across, down, 1],
            [across.div_ceil(4), down.div_ceil(4), deep.div_ceil(4)],
            [1; 3],
        ];
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("eyes"),
            timestamp_writes: stamps.compute(Part::Bloom),
        });
        for ((pipeline, group), [x, y, z]) in works.pipelines.iter().zip(&groups).zip(rounds) {
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(x, y, z);
        }
    }
}

impl Works {
    fn new(device: &wgpu::Device) -> Self {
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let uniform = buffer(wgpu::BufferBindingType::Uniform);
        let write = buffer(wgpu::BufferBindingType::Storage { read_only: false });
        let read = |view_dimension| wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension,
            multisampled: false,
        };
        let into = wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: HDR,
            view_dimension: wgpu::TextureViewDimension::D3,
        };
        let linear = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
        let compute = wgpu::ShaderStages::COMPUTE;
        let layouts = [
            layout(
                device,
                "tiles",
                compute,
                &[
                    read(wgpu::TextureViewDimension::D2),
                    write,
                    into,
                    uniform,
                    linear,
                ],
            ),
            layout(
                device,
                "soften",
                compute,
                &[into, read(wgpu::TextureViewDimension::D3)],
            ),
            layout(device, "adapt", compute, &[uniform, write, write]),
        ];
        let made = [
            ("eyes tiles", "cs_tiles"),
            ("eyes soften", "cs_soften"),
            ("eyes adapt", "cs_adapt"),
        ];
        let pipelines = std::array::from_fn(|i| {
            let (name, entry) = made[i];
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(entry),
                bind_group_layouts: &[Some(&layouts[i])],
                immediate_size: 0,
            });
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(source(Sampling::One, name).into()),
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        });
        Self {
            layouts,
            pipelines,
            rule: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("eyes"),
                size: size_of::<Rule>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            counts: storage(device, "brightness of the picture", 32 * 4),
            tiles: grid(device, "brightness of tiles"),
            linear: device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            then: None,
        }
    }
}

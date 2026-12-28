//! The sky as a clear atmosphere gives it, in tables that are made anew when the sun or the air changes.
use super::Vec3;
use super::describe::Air;
use super::pipelines::{HDR, layout};
use super::renderer::{bind, extent, texture};
use crate::GpuContext;

const LAND_KM: f64 = 6360.0;
const SPACE_KM: f64 = 6460.0;
/// Of every colour that air scatters in a kilometre at the sea. Three numbers cannot say what all wavelengths do. Those
/// of three single ones, as is usual, make evenings purple, as the red one is where ozone takes hardly anything. These,
/// [`OZONE`] and [`MIX`] are fitted to the light of 48 wavelengths, see README.md.
const AIR: [f64; 3] = [7.845e-3, 14.077e-3, 31.625e-3];
const DUST: f64 = 8.396e-3;
const OZONE: [f64; 3] = [2.351e-3, 1.728e-3, 0.0];
/// How much of each of these there is in the red, green and blue of a screen.
const MIX: [[f64; 3]; 3] = [
    [1.11408, -0.09559, -0.01849],
    [-0.05021, 1.06754, -0.01733],
    [-0.06928, 0.08560, 0.98368],
];

fn mixed(light: [f64; 3]) -> Vec3 {
    MIX.map(|row| {
        row.iter()
            .zip(light)
            .map(|(m, v)| m * v)
            .sum::<f64>()
            .max(0.0) as f32
    })
}

/// The same as in sky.wgsl.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Job {
    sun: [f32; 4],
    air: [f32; 4],
    ground: [f32; 4],
}

impl Air {
    fn scales(&self) -> [f64; 3] {
        // With nothing at all there would be nothing to divide by.
        [self.density, self.dust, self.ozone].map(|v| f64::from(v.clamp(1e-3, 100.0)))
    }

    /// The share of sunlight that reaches a height in kilometres. `up` is the sine of how high the sun
    /// stands there, and `size` half its width in radians.
    #[must_use]
    pub fn sunlight(&self, height_km: f32, up: f32, size: f32) -> Vec3 {
        let r = LAND_KM + f64::from(height_km.clamp(0.0, 99.0));
        let up = f64::from(up.clamp(-1.0, 1.0));
        let horizon = -(1.0 - (LAND_KM / r).powi(2)).sqrt();
        let size = f64::from(size.max(1e-4));
        let part = ((up - horizon) / (2.0 * size) + 0.5).clamp(0.0, 1.0);
        let part = part * part * (3.0 - 2.0 * part);
        // What is still above the horizon comes from there.
        let up = up.max(horizon);
        let way = -r * up + (r * r * (up * up - 1.0) + SPACE_KM * SPACE_KM).sqrt();
        let [density, dust, ozone] = self.scales();
        const STEPS: u32 = 64;
        let mut lost = [0.0; 3];
        let mut from = 0.0;
        for i in 1..=STEPS {
            let to = way * (f64::from(i) / f64::from(STEPS)).powi(2);
            let t = 0.5 * (from + to);
            let h = ((r * r + t * t + 2.0 * r * t * up).sqrt() - LAND_KM).max(0.0);
            for (k, lost) in lost.iter_mut().enumerate() {
                *lost += (to - from)
                    * (AIR[k] * density * (-h / 8.0).exp()
                        + DUST * dust * (-h / 1.2).exp()
                        + OZONE[k] * ozone * (1.0 - (h - 25.0).abs() / 15.0).max(0.0));
            }
            from = to;
        }
        mixed(lost.map(|lost| part * (-lost).exp()))
    }

    /// What a metre of air at the sea takes of the light that goes through it, and what the dust in it does.
    pub(super) fn parts(&self) -> [Vec3; 2] {
        let [density, dust, _] = self.scales();
        [
            mixed(AIR.map(|air| air * density * 1e-3)),
            [(DUST * dust * 1e-3) as f32; 3],
        ]
    }

    /// Both together.
    pub(super) fn thickness(&self) -> Vec3 {
        let [air, dust] = self.parts();
        std::array::from_fn(|k| air[k] + dust[k])
    }

    /// How far below the level of the eye the land ends, in radians.
    pub(super) fn dip(&self) -> f32 {
        (LAND_KM / (LAND_KM + self.above())).acos() as f32
    }

    fn above(&self) -> f64 {
        f64::from(self.height.clamp(1.0, 50_000.0)) * 1e-3
    }
}

pub(super) struct Atmosphere {
    layout: wgpu::BindGroupLayout,
    through: (wgpu::ComputePipeline, wgpu::TextureView),
    many: (wgpu::ComputePipeline, wgpu::TextureView),
    seen: (wgpu::ComputePipeline, wgpu::TextureView),
    sampler: wgpu::Sampler,
    /// What the tables hold, and the sine of the height of the sun in the last one.
    made: Option<(Air, f32, f32)>,
}

impl Atmosphere {
    pub(super) fn new(device: &wgpu::Device, source: &str) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sky"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let image = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let types = [
            wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            image,
            image,
            wgpu::BindingType::StorageTexture {
                access: wgpu::StorageTextureAccess::WriteOnly,
                format: HDR,
                view_dimension: wgpu::TextureViewDimension::D2,
            },
        ];
        let layout = layout(device, "sky", wgpu::ShaderStages::COMPUTE, &types);
        let pipelines = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sky"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pass = |entry, width, height| {
            let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipelines),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            });
            let table = device.create_texture(&wgpu::TextureDescriptor {
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
                ..texture(entry, extent(width, height, 1), HDR, 1)
            });
            (pipeline, table.create_view(&Default::default()))
        };
        Self {
            through: pass("cs_through", 256, 64),
            many: pass("cs_many", 32, 32),
            seen: pass("cs_seen", 192, 160),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("sky"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            layout,
            made: None,
        }
    }

    /// What `air.wgsl` reads.
    pub(super) const fn picture(&self) -> &wgpu::TextureView {
        &self.seen.1
    }

    /// Makes what has changed. `up` is the sine of the height of the sun, and `size` half its width.
    pub(super) fn prepare(&mut self, ctx: &GpuContext, air: Air, up: f32, size: f32) {
        let now = (air, up, size);
        if self.made == Some(now) {
            return;
        }
        let device = &ctx.device;
        let [density, dust, ozone] = air.scales().map(|v| v as f32);
        let job = Job {
            sun: [up, size.max(1e-4), air.above() as f32, 0.0],
            air: [density, dust, ozone, 0.0],
            ground: [air.land[0], air.land[1], air.land[2], 0.0],
        };
        let job = wgpu::util::DeviceExt::create_buffer_init(
            device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("sky"),
                contents: bytemuck::bytes_of(&job),
                usage: wgpu::BufferUsages::UNIFORM,
            },
        );
        let spare = device
            .create_texture(&wgpu::TextureDescriptor {
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                ..texture("spare", extent(1, 1, 1), HDR, 1)
            })
            .create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut run = |(pipeline, to): &(wgpu::ComputePipeline, wgpu::TextureView),
                       from: [_; 2]| {
            use wgpu::BindingResource::{Sampler, TextureView};
            let group = bind(
                device,
                "sky",
                &self.layout,
                &[
                    job.as_entire_binding(),
                    Sampler(&self.sampler),
                    TextureView(from[0]),
                    TextureView(from[1]),
                    TextureView(to),
                ],
            );
            let size = to.texture().size();
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(size.width.div_ceil(8), size.height.div_ceil(8), 1);
        };
        if self
            .made
            .is_none_or(|(old, _, was)| old != air || was != size)
        {
            run(&self.through, [&spare; 2]);
            run(&self.many, [&self.through.1, &spare]);
        }
        run(&self.seen, [&self.through.1, &self.many.1]);
        crate::submit(&ctx.queue, Some(encoder.finish()));
        self.made = Some(now);
    }
}

//! The sky as a clear atmosphere gives it, in tables that are made anew when the sun or the air changes.
use super::Vec3;
use super::describe::Air;
use super::pipelines::{HDR, layout};
use super::renderer::{bind, extent, texture};
use super::texture::half;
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

/// The size of what the sky looks like, of which there are two, one below the other. That of the moon is for when there
/// is one.
const SEEN: [u32; 2] = [192, 160];
/// The face of the moon that it always turns to us: square roots of how bright it is, 1 for twice the average. Seen
/// from far away and north up, and what is at its edge goes on outside. From NASA's CGI Moon Kit.
const MOON: &[u8] = include_bytes!("../../assets/moon.gray");
const MOON_SIDE: usize = 128;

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

    /// By how many radians all of a sun has set, seen from a height in kilometres, or a negative number.
    pub(super) fn set(height_km: f32, up: f32, size: f32) -> f32 {
        let r = LAND_KM + f64::from(height_km.clamp(0.0, 99.0));
        let dip = (LAND_KM / r).acos() as f32;
        -up.clamp(-1.0, 1.0).asin() - dip - size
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
    /// What the tables hold.
    made: Option<(Air, Shining)>,
}

/// The sine of the height of what shines brightest, half its width, and the sine of the height of the other if there
/// is one.
pub(super) type Shining = (f32, f32, Option<f32>);

/// The moon and then ever smaller ones beside it, one below the other, as half floats of all four channels.
fn moons() -> Vec<([usize; 2], usize, Vec<[u16; 4]>)> {
    let mut all = Vec::new();
    let mut side = MOON_SIDE;
    let mut face: Vec<f32> = MOON
        .iter()
        .map(|v| 2.0 * (f32::from(*v) / 255.0).powi(2))
        .collect();
    let mut place = [0, 0];
    while side >= 8 {
        let texels = face.iter().map(|v| [half(*v); 4]).collect();
        all.push((place, side, texels));
        place = if side == MOON_SIDE {
            [MOON_SIDE, 0]
        } else {
            [MOON_SIDE, place[1] + side]
        };
        let wide = side;
        side /= 2;
        face = (0..side * side)
            .map(|i| {
                let (x, y) = (2 * (i % side), 2 * (i / side));
                let at = |x: usize, y: usize| face[y * wide + x];
                0.25 * (at(x, y) + at(x + 1, y) + at(x, y + 1) + at(x + 1, y + 1))
            })
            .collect();
    }
    all
}

impl Atmosphere {
    pub(super) fn new(ctx: &GpuContext, source: &str) -> Self {
        let device = &ctx.device;
        let module = super::pipelines::trusted(
            device,
            wgpu::ShaderModuleDescriptor {
                label: Some("sky"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            },
        );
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
        let pass = |entry, width, height, more| {
            let pipeline = crate::compute_pipeline(
                device,
                &wgpu::ComputePipelineDescriptor {
                    label: Some(entry),
                    layout: Some(&pipelines),
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    cache: None,
                },
            );
            let table = device.create_texture(&wgpu::TextureDescriptor {
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::STORAGE_BINDING
                    | more,
                ..texture(entry, extent(width, height, 1), HDR, 1)
            });
            (pipeline, table.create_view(&Default::default()))
        };
        let none = wgpu::TextureUsages::empty();
        let [across, down] = SEEN;
        let seen = pass(
            "cs_seen",
            across,
            2 * down + MOON_SIDE as u32,
            wgpu::TextureUsages::COPY_DST,
        );
        for ([x, y], side, texels) in moons() {
            let side = side as u32;
            ctx.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: seen.1.texture(),
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: x as u32,
                        y: 2 * down + y as u32,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                bytemuck::cast_slice(&texels),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(8 * side),
                    rows_per_image: None,
                },
                extent(side, side, 1),
            );
        }
        Self {
            through: pass("cs_through", 256, 64, none),
            many: pass("cs_many", 32, 32, none),
            seen,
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

    /// Makes what has changed.
    pub(super) fn prepare(&mut self, ctx: &GpuContext, air: Air, shining: Shining) {
        let now = (air, shining);
        if self.made == Some(now) {
            return;
        }
        let device = &ctx.device;
        let (up, size, other) = shining;
        let [density, dust, ozone] = air.scales().map(|v| v as f32);
        // The second is made below the first.
        let job = |up: f32, second: f32| {
            let job = Job {
                sun: [up, size.max(1e-4), air.above() as f32, second],
                air: [density, dust, ozone, 0.0],
                ground: [air.land[0], air.land[1], air.land[2], 0.0],
            };
            wgpu::util::DeviceExt::create_buffer_init(
                device,
                &wgpu::util::BufferInitDescriptor {
                    label: Some("sky"),
                    contents: bytemuck::bytes_of(&job),
                    usage: wgpu::BufferUsages::UNIFORM,
                },
            )
        };
        let first = job(up, 0.0);
        let spare = device
            .create_texture(&wgpu::TextureDescriptor {
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                ..texture("spare", extent(1, 1, 1), HDR, 1)
            })
            .create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut run = |(pipeline, to): &(wgpu::ComputePipeline, wgpu::TextureView),
                       from: [_; 2],
                       job: &wgpu::Buffer,
                       size: [u32; 2]| {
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
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        };
        if self
            .made
            .is_none_or(|(old, (_, was, _))| old != air || was != size)
        {
            run(&self.through, [&spare; 2], &first, [256, 64]);
            run(&self.many, [&self.through.1, &spare], &first, [32, 32]);
        }
        run(&self.seen, [&self.through.1, &self.many.1], &first, SEEN);
        if let Some(up) = other {
            let from = [&self.through.1, &self.many.1];
            run(&self.seen, from, &job(up, 1.0), SEEN);
        }
        crate::submit(&ctx.queue, Some(encoder.finish()));
        self.made = Some(now);
    }
}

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
            let module = super::pipelines::trusted(
                device,
                wgpu::ShaderModuleDescriptor {
                    label: Some(name),
                    source: wgpu::ShaderSource::Wgsl(source(Sampling::One, name).into()),
                },
            );
            crate::compute_pipeline(
                device,
                &wgpu::ComputePipelineDescriptor {
                    label: Some(entry),
                    layout: Some(&layout),
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    cache: None,
                },
            )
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

/// The temperature of light that is white without a change, in kelvin.
pub(super) const DAYLIGHT: f32 = 6500.0;

/// What makes light of a temperature in kelvin look as daylight does, for linear red, green and blue: rows of a matrix
/// that changes how strongly each kind of cone in the eye answers (Bradford). Brightness stays.
pub(super) fn white(kelvin: f32) -> [[f32; 3]; 3] {
    type Rows = [[f64; 3]; 3];
    const TO_CONES: Rows = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    const FROM_CONES: Rows = [
        [0.986_992_9, -0.147_054_3, 0.159_962_7],
        [0.432_305_3, 0.518_360_3, 0.049_291_2],
        [-0.008_528_7, 0.040_042_8, 0.968_486_7],
    ];
    const TO_XYZ: Rows = [
        [0.412_456_4, 0.357_576_1, 0.180_437_5],
        [0.212_672_9, 0.715_152_2, 0.072_175],
        [0.019_333_9, 0.119_192, 0.950_304_1],
    ];
    const FROM_XYZ: Rows = [
        [3.240_454_2, -1.537_138_5, -0.498_531_4],
        [-0.969_266, 1.876_010_8, 0.041_556],
        [0.055_643_4, -0.204_025_9, 1.057_225_2],
    ];
    let times = |a: &Rows, b: &Rows| -> Rows {
        std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
    };
    // The light of a black body as cones see it, by its place in the chart of colours (Kim et al. 2002).
    let cones = |kelvin: f64| -> [f64; 3] {
        let t = 1e3 / kelvin;
        let cubic = |[a, b, c, d]: [f64; 4], v: f64| ((a * v + b) * v + c) * v + d;
        let x = if kelvin < 4000.0 {
            cubic([-0.266_123_9, -0.234_358_9, 0.877_695_6, 0.179_91], t)
        } else {
            cubic([-3.025_846_9, 2.107_037_9, 0.222_634_7, 0.240_39], t)
        };
        let of_x = if kelvin < 2222.0 {
            [-1.106_381_4, -1.348_110_2, 2.185_558_32, -0.202_196_83]
        } else if kelvin < 4000.0 {
            [-0.954_947_6, -1.374_185_93, 2.091_370_15, -0.167_488_67]
        } else {
            [3.081_758, -5.873_386_7, 3.751_129_97, -0.370_014_83]
        };
        let y = cubic(of_x, x);
        let light = [x / y, 1.0, (1.0 - x - y) / y];
        TO_CONES.map(|row| (0..3).map(|k| row[k] * light[k]).sum())
    };
    let [from, to] = [
        f64::from(kelvin.clamp(1700.0, 20_000.0)),
        f64::from(DAYLIGHT),
    ]
    .map(cones);
    let scaled: Rows = std::array::from_fn(|i| TO_CONES[i].map(|v| v * to[i] / from[i]));
    let all = times(&times(&FROM_XYZ, &times(&FROM_CONES, &scaled)), &TO_XYZ);
    all.map(|row| row.map(|v| v as f32))
}

#[cfg(test)]
mod tests {
    use super::white;

    fn through(rows: [[f32; 3]; 3], light: [f32; 3]) -> [f32; 3] {
        rows.map(|row| (0..3).map(|k| row[k] * light[k]).sum())
    }

    #[test]
    fn light_of_the_chosen_temperature_is_white() {
        for (light, kelvin) in [
            // Linear red, green and blue of black bodies, of the same brightness, from the tables of Charity.
            ([1.0, 1.0, 1.0], 6500.0),
            ([1.0, 0.7084, 0.4910], 4500.0),
            ([1.0, 0.4543, 0.1485], 3000.0),
        ] {
            let [r, g, b] = through(white(kelvin), light);
            println!("{kelvin}: {r:.3} {g:.3} {b:.3}");
            assert!((r / g - 1.0).abs() < 0.15 && (b / g - 1.0).abs() < 0.12);
            let bright = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
            assert!((bright([r, g, b]) / bright(light) - 1.0).abs() < 0.03);
        }
        // Daylight then is blue.
        let [r, g, b] = through(white(3000.0), [1.0; 3]);
        assert!(b > 1.5 * g && g > r, "{r} {g} {b}");
    }
}

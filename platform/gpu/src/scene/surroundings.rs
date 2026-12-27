//! Light from a picture of everything around the scene.
use super::loading::ModelLoader;
use super::model::decode_picture;
use super::pipelines::HDR;
use super::renderer::{bind, extent, texture};
use crate::GpuContext;
use mediaio::hdr::decode_hdr;
use mediaio::limits::DecodeLimits;
use wgpu::util::{DeviceExt, TextureDataOrder};

/// Levels of the cube that surfaces reflect. The last is what a fully rough one shows.
const LEVELS: u32 = 6;
const MATTE_SIDE: u32 = 32;

/// Linear light from every direction, as latitude and longitude. The middle of the picture lies
/// towards +X, and +Z is a quarter of its width to the right of that.
#[derive(Clone, Debug, PartialEq)]
pub struct Panorama {
    pub width: u32,
    pub height: u32,
    /// Top row first.
    pub pixels: Vec<[f32; 3]>,
}

impl Panorama {
    /// Reads a Radiance `.hdr`, or a PNG or JPEG, whose brightest white is then 1.
    pub fn from_file(bytes: &[u8]) -> Result<Self, String> {
        if bytes.starts_with(b"#?") {
            let limits = DecodeLimits {
                max_bytes: 1 << 30,
                ..DecodeLimits::standard_4k()
            };
            let image = decode_hdr(bytes, &limits).map_err(|e| e.to_string())?;
            return Ok(Self {
                width: image.width,
                height: image.height,
                pixels: image.pixels,
            });
        }
        let image = decode_picture(bytes)?;
        let light: Vec<f32> = (0..=255)
            .map(|v| {
                let v = v as f32 / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            })
            .collect();
        let texels = image.rgba.as_chunks::<4>().0.iter();
        Ok(Self {
            width: image.width,
            height: image.height,
            pixels: texels
                .map(|&[r, g, b, _]| [r, g, b].map(|c| light[usize::from(c)]))
                .collect(),
        })
    }

    pub(super) fn check(&self, limit: u32) -> Result<(), String> {
        let Self { width, height, .. } = *self;
        if width == 0 || height == 0 || width.max(height) > limit {
            return Err(format!("panorama of {width}x{height} pixels"));
        }
        if self.pixels.len() as u64 != u64::from(width) * u64::from(height) {
            let count = self.pixels.len();
            return Err(format!("{count} pixels for a {width}x{height} panorama"));
        }
        if self.pixels.iter().flatten().any(|v| !v.is_finite()) {
            return Err("panorama has light that is not finite".into());
        }
        Ok(())
    }
}

/// Three mantissas of nine bits that share an exponent.
fn shared_exponent(c: [f32; 3]) -> u32 {
    let c = c.map(|v| v.clamp(0.0, 65408.0));
    let most = c[0].max(c[1]).max(c[2]);
    if most < 1e-7 {
        return 0;
    }
    let mut exponent = (most.log2().floor() as i32 + 1).max(-15);
    // Rounding may carry the largest one over.
    if (most * 2.0_f32.powi(9 - exponent)).round() > 511.0 {
        exponent += 1;
    }
    let scale = 2.0_f32.powi(9 - exponent);
    let [r, g, b] = c.map(|v| (v * scale).round() as u32);
    r | g << 9 | b << 18 | ((exponent + 15) as u32) << 27
}

/// Side of the cubes that the painted sky becomes. It has nothing sharp in it.
const PAINTED_SIDE: u32 = 64;

/// What the scene pass reads of the surroundings.
pub(super) struct Surroundings {
    source: wgpu::Texture,
    mirror: wgpu::Texture,
    matte: wgpu::Texture,
    pub mirror_view: wgpu::TextureView,
    pub matte_view: wgpu::TextureView,
    pub picture: wgpu::TextureView,
}

/// Turns panoramas and the painted sky into [`Surroundings`].
pub(super) struct Blurrer {
    layout: wgpu::BindGroupLayout,
    unroll: wgpu::ComputePipeline,
    paint: wgpu::ComputePipeline,
    shrink: wgpu::ComputePipeline,
    blur: wgpu::ComputePipeline,
    soften: wgpu::ComputePipeline,
    sampler: wgpu::Sampler,
    clamped: wgpu::Sampler,
    globals: wgpu::Buffer,
}

fn whole(t: &wgpu::Texture, level: Option<u32>) -> wgpu::TextureView {
    t.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::Cube),
        base_mip_level: level.unwrap_or(0),
        mip_level_count: level.map(|_| 1),
        ..Default::default()
    })
}

impl Surroundings {
    fn new(device: &wgpu::Device, side: u32, picture: wgpu::TextureView) -> Self {
        let cube = |label, side: u32, levels| {
            device.create_texture(&wgpu::TextureDescriptor {
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
                ..texture(label, extent(side, side, 6), HDR, levels)
            })
        };
        let mirror = cube("mirrored surroundings", side, LEVELS);
        let matte = cube("matte surroundings", MATTE_SIDE, 1);
        Self {
            source: cube("surroundings as they are", side, side.ilog2() + 1),
            mirror_view: whole(&mirror, None),
            matte_view: whole(&matte, None),
            mirror,
            matte,
            picture,
        }
    }
}

fn upload_picture(ctx: &GpuContext, width: u32, height: u32, texels: &[u32]) -> wgpu::TextureView {
    let format = wgpu::TextureFormat::Rgb9e5Ufloat;
    let picture = ctx.device.create_texture_with_data(
        &ctx.queue,
        &texture("panorama", extent(width, height, 1), format, 1),
        TextureDataOrder::LayerMajor,
        bytemuck::cast_slice(texels),
    );
    picture.create_view(&Default::default())
}

impl Blurrer {
    /// `globals` holds the colours of the painted sky.
    pub(super) fn new(device: &wgpu::Device, source: &str, globals: wgpu::Buffer) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("surroundings"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        use wgpu::TextureViewDimension::{Cube, D2, D2Array};
        let image = |view_dimension| wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension,
            multisampled: false,
        };
        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let types = [
            uniform,
            wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            image(D2),
            image(Cube),
            wgpu::BindingType::StorageTexture {
                access: wgpu::StorageTextureAccess::WriteOnly,
                format: HDR,
                view_dimension: D2Array,
            },
            uniform,
            wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            image(D2Array),
            image(D2Array),
        ];
        let layout =
            super::pipelines::layout(device, "surroundings", wgpu::ShaderStages::COMPUTE, &types);
        let pipelines = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("surroundings"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |entry| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipelines),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Self {
            unroll: pipeline("cs_unroll"),
            paint: pipeline("cs_paint"),
            shrink: pipeline("cs_shrink"),
            blur: pipeline("cs_blur"),
            soften: pipeline("cs_soften"),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("panorama"),
                address_mode_u: wgpu::AddressMode::Repeat,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..Default::default()
            }),
            clamped: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("clouds"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            layout,
            globals,
        }
    }

    /// Room for the light of the painted sky. [`Blurrer::paint`] fills it.
    /// `computed` is that of [`super::sky::Atmosphere`].
    pub(super) fn blank(&self, ctx: &GpuContext, computed: &wgpu::TextureView) -> Surroundings {
        Surroundings::new(&ctx.device, PAINTED_SIDE, computed.clone())
    }

    pub(super) fn unroll(&self, loader: &ModelLoader, panorama: &Panorama) -> Surroundings {
        let ctx = loader.context();
        let (width, height) = (panorama.width, panorama.height);
        let packed = loader.light_now((width, height), &panorama.pixels);
        let picture = packed.unwrap_or_else(|| {
            let texels = panorama.pixels.iter().map(|c| shared_exponent(*c));
            upload_picture(ctx, width, height, &texels.collect::<Vec<_>>())
        });
        // About as fine as the picture.
        let side = (panorama.width / 4).next_power_of_two().clamp(64, 512);
        let out = Surroundings::new(&ctx.device, side, picture);
        self.fill(ctx, &self.unroll, 256, None, &out);
        out
    }

    /// Takes the light of the sky that the globals describe. `clouds` are those of [`super::clouds::Clouds`].
    pub(super) fn paint(
        &self,
        ctx: &GpuContext,
        clouds: &[wgpu::TextureView; 2],
        into: &Surroundings,
    ) {
        self.fill(ctx, &self.paint, 64, Some(clouds), into);
    }

    /// Fills the first cube with `first` and blurs the others from it.
    fn fill(
        &self,
        ctx: &GpuContext,
        first: &wgpu::ComputePipeline,
        samples: u32,
        clouds: Option<&[wgpu::TextureView; 2]>,
        out: &Surroundings,
    ) {
        let device = &ctx.device;
        let Surroundings {
            source,
            mirror,
            matte,
            ..
        } = out;
        let side = source.width() as f32;
        // What a pass does not read is bound to something it does not write either.
        let spare = device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            ..texture("spare", extent(1, 1, 6), HDR, 1)
        });
        let none = [(); 2].map(|()| {
            spare.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            })
        });
        let spare = whole(&spare, None);
        let [maps, shade] = clouds.unwrap_or(&none);
        let run = |pipeline, job: [f32; 4], from: &wgpu::TextureView, to: &wgpu::Texture, level| {
            use wgpu::BindingResource::{Sampler, TextureView};
            let job = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("surroundings"),
                contents: bytemuck::bytes_of(&job),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let faces = to.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            });
            let group = bind(
                device,
                "surroundings",
                &self.layout,
                &[
                    job.as_entire_binding(),
                    Sampler(&self.sampler),
                    TextureView(&out.picture),
                    TextureView(from),
                    TextureView(&faces),
                    self.globals.as_entire_binding(),
                    Sampler(&self.clamped),
                    TextureView(maps),
                    TextureView(shade),
                ],
            );
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &group, &[]);
                let groups = (to.width() >> level).max(1).div_ceil(8);
                pass.dispatch_workgroups(groups, groups, 6);
            }
            // One at a time, so that no single submission holds up the desktop.
            crate::submit(&ctx.queue, Some(encoder.finish()));
        };
        run(first, [0.0; 4], &spare, source, 0);
        for level in 1..source.mip_level_count() {
            let above = whole(source, Some(level - 1));
            run(&self.shrink, [0.0; 4], &above, source, level);
        }
        let from = whole(source, None);
        run(&self.shrink, [0.0; 4], &from, mirror, 0);
        let last = mirror.mip_level_count() - 1;
        for level in 1..=last {
            let roughness = level as f32 / last as f32;
            let job = [roughness, samples as f32, side, 0.0];
            run(&self.blur, job, &from, mirror, level);
        }
        let job = [0.0, 2.0 * samples as f32, side, 0.0];
        run(&self.soften, job, &from, matte, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_exponents_keep_light_to_one_part_in_five_hundred() {
        let undo = |bits: u32| {
            let scale = 2.0_f32.powi((bits >> 27) as i32 - 24);
            [0, 9, 18].map(|at| (bits >> at & 511) as f32 * scale)
        };
        for v in [1.0, 0.999, 0.18, 511.6, 1.0 / 3.0, 40000.0, 3e-4] {
            let c = [v, v * 0.5, 0.0];
            let back = undo(shared_exponent(c));
            for (a, b) in c.iter().zip(back) {
                assert!((a - b).abs() <= v / 500.0, "{c:?} {back:?}");
            }
        }
        assert_eq!(undo(shared_exponent([1e9, -1.0, 0.0])), [65408.0, 0.0, 0.0]);
        assert_eq!(shared_exponent([0.0; 3]), 0);
    }
}

//! Light from a picture of everything around the scene.
use super::describe::{Moon, Sky};
use super::loading::ModelLoader;
use super::model::decode_picture;
use super::pipelines::HDR;
use super::renderer::{bind, extent, texture};
use super::{Vec3, dot};
use crate::GpuContext;
use bytemuck::cast_slice;
use foundation::file_bytes::FileBytes;
use mediaio::hdr::decode_hdr;
use mediaio::limits::DecodeLimits;
use picture_blocks::{Kind, Packed, Store, Sum};
use std::sync::Arc;
use wgpu::util::{DeviceExt, TextureDataOrder};

/// Levels of the cube that surfaces reflect. The last is what a fully rough one shows.
const LEVELS: u32 = 6;
const MATTE_SIDE: u32 = 32;
/// The cells of a sky and the ways to its bright ones, as `sky_cells.wgsl` lays them out.
const PARTS: (u32, u32) = (192, 32 + 6);
/// Raised whenever the same picture would light the scene another way for a reason that the shader
/// does not show, so that what was kept of it is made anew.
const MADE: u32 = 1;
/// Bytes of a pixel of the cubes.
const PIXEL: u32 = 8;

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
    /// For the rays of probes, see `sky_cells.wgsl`. Empty for a painted sky.
    pub parts: wgpu::TextureView,
}

/// One pass that fills a level of a cube.
struct Run {
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    /// Across and down each of the six faces.
    groups: u32,
}

impl Run {
    fn encode(&self, encoder: &mut wgpu::CommandEncoder) {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.dispatch_workgroups(self.groups, self.groups, 6);
    }
}

/// What the painted light depends on: the sky, the direction of the sun, and the light of that and of
/// the moon.
pub(super) type SkyLight = (Sky, Vec3, [Vec3; 2]);

/// Whether nobody would see one turn into the other: the sun and the moon have moved by a fifth of a
/// degree at most, and their light has changed by a fiftieth.
pub(super) fn is_much_like(a: &SkyLight, b: &SkyLight) -> bool {
    let near = |a: Vec3, b: Vec3| {
        let away = [0, 1, 2].map(|i| a[i] - b[i]);
        dot(away, away) < 0.0035 * 0.0035
    };
    let alike = |a: Vec3, b: Vec3| {
        let most = a
            .iter()
            .chain(&b)
            .fold(0.0_f32, |most, v| most.max(v.abs()));
        (0..3).all(|i| (a[i] - b[i]).abs() <= 0.02 * most)
    };
    let moons = match (a.0.moon, b.0.moon) {
        (Some(a), Some(b)) => {
            let direction = b.direction;
            Moon { direction, ..a } == b && near(a.direction, direction)
        }
        (a, b) => a == b,
    };
    let without = |sky: Sky| Sky { moon: None, ..sky };
    moons && without(a.0) == without(b.0) && near(a.1, b.1) && (0..2).all(|i| alike(a.2[i], b.2[i]))
}

/// How many pictures share the work when a sky is painted slowly.
const STEPS: usize = 4;

/// The light of the painted sky, and what it takes to renew it.
pub(super) struct Painted {
    pub around: Surroundings,
    /// Made when they are first needed, and again when the clouds have other pictures.
    runs: Vec<Run>,
    /// The first run that is yet to come of a sky that is being painted over several pictures.
    next: usize,
}

impl Painted {
    /// For when the clouds have got other pictures.
    pub(super) fn forget(&mut self) {
        self.runs.clear();
        self.next = 0;
    }

    /// Whether part of the light is still that of an earlier sky.
    pub(super) fn is_partly_old(&self) -> bool {
        self.next > 0
    }
}

/// Turns panoramas and the painted sky into [`Surroundings`].
pub(super) struct Blurrer {
    layout: wgpu::BindGroupLayout,
    unroll: wgpu::ComputePipeline,
    paint: wgpu::ComputePipeline,
    shrink: wgpu::ComputePipeline,
    blur: wgpu::ComputePipeline,
    soften: wgpu::ComputePipeline,
    parts_layout: wgpu::BindGroupLayout,
    average: wgpu::ComputePipeline,
    parts: wgpu::ComputePipeline,
    sampler: wgpu::Sampler,
    clamped: wgpu::Sampler,
    globals: wgpu::Buffer,
    /// Of the shader, for what is kept of its work.
    shader: Sum,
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
        let parts = device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            ..texture(
                "bright parts of the sky",
                extent(PARTS.0, PARTS.1, 1),
                wgpu::TextureFormat::Rgba32Float,
                1,
            )
        });
        let cube = |label, side: u32, levels| {
            use wgpu::TextureUsages as Use;
            device.create_texture(&wgpu::TextureDescriptor {
                // The blurred ones are copied from and to the disk.
                usage: Use::TEXTURE_BINDING | Use::STORAGE_BINDING | Use::COPY_SRC | Use::COPY_DST,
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
            parts: parts.create_view(&Default::default()),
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
    pub(super) fn new(
        device: &wgpu::Device,
        source: &str,
        parts: &str,
        globals: wgpu::Buffer,
    ) -> Self {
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
        let made = |label, source: &str, layout: &wgpu::BindGroupLayout| {
            let module = super::pipelines::trusted(
                device,
                wgpu::ShaderModuleDescriptor {
                    label: Some(label),
                    source: wgpu::ShaderSource::Wgsl(source.into()),
                },
            );
            let pipelines = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            });
            move |entry| {
                crate::compute_pipeline(
                    device,
                    &wgpu::ComputePipelineDescriptor {
                        label: Some(entry),
                        layout: Some(&pipelines),
                        module: &module,
                        entry_point: Some(entry),
                        compilation_options: Default::default(),
                        cache: None,
                    },
                )
            }
        };
        let pipeline = made("surroundings", source, &layout);
        let written = |format| wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format,
            view_dimension: D2,
        };
        let types = [
            wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            image(Cube),
            written(HDR),
            image(D2),
            written(wgpu::TextureFormat::Rgba32Float),
        ];
        let parts_layout =
            super::pipelines::layout(device, "sky parts", wgpu::ShaderStages::COMPUTE, &types);
        let look = made("sky parts", parts, &parts_layout);
        Self {
            unroll: pipeline("cs_unroll"),
            paint: pipeline("cs_paint"),
            shrink: pipeline("cs_shrink"),
            blur: pipeline("cs_blur"),
            soften: pipeline("cs_soften"),
            average: look("cs_average"),
            parts: look("cs_parts"),
            parts_layout,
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
            shader: Sum::of_all(&[source.as_bytes()]),
        }
    }

    /// Room for the light of the painted sky. [`Blurrer::paint`] fills it.
    /// `computed` is that of [`super::sky::Atmosphere`].
    pub(super) fn blank(&self, ctx: &GpuContext, computed: &wgpu::TextureView) -> Painted {
        Painted {
            around: Surroundings::new(&ctx.device, PAINTED_SIDE, computed.clone()),
            runs: Vec::new(),
            next: 0,
        }
    }

    pub(super) fn unroll(&self, loader: &ModelLoader, panorama: &Panorama) -> Surroundings {
        let (width, height) = (panorama.width, panorama.height);
        let sum = Sum::of(width, height, Kind::Light, cast_slice(&panorama.pixels));
        let picture = picture_of(loader, sum, panorama);
        let out = Surroundings::new(&loader.context().device, side_for(width), picture);
        self.fill(loader.context(), &self.unroll, 256, &out);
        self.find_parts(loader.context(), &out);
        out
    }

    /// The same for a picture that is still a file, for a card that takes pictures with no side
    /// longer than `limit`. What an earlier start has made of it is taken from the disk, and if all
    /// of that is there, the file is not even unpacked. Otherwise it is kept for the next start.
    pub(super) fn surround(
        &self,
        loader: &ModelLoader,
        file: &FileBytes,
        limit: u32,
    ) -> Result<Surroundings, String> {
        let ctx = loader.context();
        let of = file.sum().map_err(|e| format!("cannot be read: {e}"))?;
        let named = |what: &[u8]| Sum::of_all(&[what, &MADE.to_le_bytes(), &of]);
        let picture_name = named(b"sky picture");
        let shader = self.shader.bytes();
        let light_name = Sum::of_all(&[b"sky light", &MADE.to_le_bytes(), &shader, &of]);
        let light = loader.kept_store().and_then(|store| store.find(light_name));
        let light = light.and_then(Light::read);
        let fitting = |size: (u32, u32)| size.0.max(size.1) <= limit;
        let light = light.filter(|light| fitting(light.size));
        if let Some(light) = &light
            && let Some(picture) = kept_picture(loader, picture_name, light.size)
        {
            let picture = loader.picture_now(&picture);
            let out = Surroundings::new(&ctx.device, side_for(light.size.0), picture);
            light.put(ctx, &out);
            self.find_parts(ctx, &out);
            return Ok(out);
        }
        let bytes = file.read().map_err(|e| format!("cannot be read: {e}"))?;
        let panorama = Panorama::from_file(&bytes)?;
        panorama.check(limit)?;
        let size = (panorama.width, panorama.height);
        let picture = picture_of(loader, picture_name, &panorama);
        let out = Surroundings::new(&ctx.device, side_for(size.0), picture);
        match light.filter(|light| light.size == size) {
            Some(light) => light.put(ctx, &out),
            None => {
                self.fill(ctx, &self.unroll, 256, &out);
                if let Some(store) = loader.kept_store() {
                    keep(ctx, &out, size, store.clone(), light_name);
                }
            }
        }
        self.find_parts(ctx, &out);
        Ok(out)
    }

    /// Finds what is bright in a photographed sky once its cubes are filled.
    fn find_parts(&self, ctx: &GpuContext, out: &Surroundings) {
        let device = &ctx.device;
        let made = |width, height| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    usage: wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::STORAGE_BINDING,
                    ..texture("cells of the sky", extent(width, height, 1), HDR, 1)
                })
                .create_view(&Default::default())
        };
        let (width, height) = (PARTS.0, PARTS.0 / 6);
        let (averages, spare) = (made(width, height), made(1, 1));
        let sky = whole(&out.mirror, Some(0));
        let mut encoder = device.create_command_encoder(&Default::default());
        for (pipeline, into, from, groups) in [
            (&self.average, &averages, &spare, (width / 8, height / 8)),
            (&self.parts, &spare, &averages, (1, 1)),
        ] {
            use wgpu::BindingResource::{Sampler, TextureView};
            let group = bind(
                device,
                "sky parts",
                &self.parts_layout,
                &[
                    Sampler(&self.sampler),
                    TextureView(&sky),
                    TextureView(into),
                    TextureView(from),
                    TextureView(&out.parts),
                ],
            );
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(groups.0, groups.1, 1);
        }
        crate::submit(&ctx.queue, Some(encoder.finish()));
    }

    /// Takes the light of the sky that the globals describe. `clouds` are those of
    /// [`super::clouds::Clouds`]. With `slowly` it does a part of the work, and whoever calls it goes
    /// on with that for as long as [`Painted::is_partly_old`]. All parts are of the sky that the
    /// globals described at the first one.
    pub(super) fn paint(
        &self,
        ctx: &GpuContext,
        clouds: &[wgpu::TextureView; 2],
        into: &mut Painted,
        slowly: bool,
    ) {
        if into.runs.is_empty() {
            into.runs = self.runs(&ctx.device, &self.paint, 64, Some(clouds), &into.around);
            into.next = 0;
        }
        let count = into.runs.len();
        // The sky itself and its smaller levels take little and belong together. What follows are the
        // blurred ones: a few for each picture.
        let blurs = LEVELS as usize;
        let (from, to) = match (slowly, into.next) {
            (false, _) => (0, count),
            (true, 0) => (0, count - blurs),
            (true, next) => (next, (next + blurs.div_ceil(STEPS - 1)).min(count)),
        };
        let mut encoder = ctx.device.create_command_encoder(&Default::default());
        for run in &into.runs[from..to] {
            run.encode(&mut encoder);
        }
        crate::submit(&ctx.queue, Some(encoder.finish()));
        into.next = if to == count { 0 } else { to };
    }

    /// Fills the first cube with `first` and blurs the others from it.
    fn fill(
        &self,
        ctx: &GpuContext,
        first: &wgpu::ComputePipeline,
        samples: u32,
        out: &Surroundings,
    ) {
        for run in self.runs(&ctx.device, first, samples, None, out) {
            let mut encoder = ctx.device.create_command_encoder(&Default::default());
            run.encode(&mut encoder);
            // One at a time, so that no single submission holds up the desktop.
            crate::submit(&ctx.queue, Some(encoder.finish()));
        }
    }

    /// All that [`Blurrer::fill`] does, in order. The last [`LEVELS`] of them read what is before those
    /// and not each other.
    fn runs(
        &self,
        device: &wgpu::Device,
        first: &wgpu::ComputePipeline,
        samples: u32,
        clouds: Option<&[wgpu::TextureView; 2]>,
        out: &Surroundings,
    ) -> Vec<Run> {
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
        let mut runs = Vec::new();
        let mut run = |pipeline: &wgpu::ComputePipeline,
                       job: [f32; 4],
                       from: &wgpu::TextureView,
                       to: &wgpu::Texture,
                       level| {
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
            runs.push(Run {
                pipeline: pipeline.clone(),
                group,
                groups: (to.width() >> level).max(1).div_ceil(8),
            });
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
        runs
    }
}

/// The side of the cubes that a picture of this width becomes: about as fine as the picture.
fn side_for(width: u32) -> u32 {
    (width / 4).next_power_of_two().clamp(64, 512)
}

/// The picture itself, as what is behind everything shows it.
fn picture_of(loader: &ModelLoader, name: Sum, panorama: &Panorama) -> wgpu::TextureView {
    let size = (panorama.width, panorama.height);
    let packed = loader.light_now(name, size, &panorama.pixels);
    packed.unwrap_or_else(|| {
        let texels = panorama.pixels.iter().map(|c| shared_exponent(*c));
        upload_picture(
            loader.context(),
            size.0,
            size.1,
            &texels.collect::<Vec<_>>(),
        )
    })
}

/// The compressed picture of this size that an earlier start has kept.
fn kept_picture(loader: &ModelLoader, name: Sum, size: (u32, u32)) -> Option<Packed> {
    let packed = loader.block_store()?.get(name)?;
    (packed.kind == Kind::Light && (packed.width, packed.height) == size).then_some(packed)
}

/// Each level of the blurred cubes: which of them, the level, and its side.
fn blurred(side: u32) -> impl Iterator<Item = (bool, u32, u32)> {
    let mirror = (0..LEVELS).map(move |level| (false, level, side >> level));
    mirror.chain([(true, 0, MATTE_SIDE)])
}

/// What [`keep`] has written of the blurred cubes, after the width and height of the picture.
struct Light {
    size: (u32, u32),
    file: Vec<u8>,
}

impl Light {
    /// The bytes before those of the cubes.
    const HEAD: usize = 8;

    /// `None` unless it holds all that a picture of the size it names needs.
    fn read(file: Vec<u8>) -> Option<Self> {
        let [width, height] = [0, 4].map(|at| {
            let number = file.get(at..at + 4)?.try_into().ok()?;
            Some(u32::from_le_bytes(number))
        });
        let size = (width?, height?);
        let levels = blurred(side_for(size.0)).map(|(.., side)| bytes_of_level(side));
        let whole = file.len() == Self::HEAD + levels.sum::<usize>();
        (whole && size.0 > 0 && size.1 > 0).then_some(Self { size, file })
    }

    fn put(&self, ctx: &GpuContext, out: &Surroundings) {
        let mut rest = &self.file[Self::HEAD..];
        for (matte, level, side) in blurred(side_for(self.size.0)) {
            let (bytes, after) = rest.split_at(bytes_of_level(side));
            rest = after;
            let layout = wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(side * PIXEL),
                rows_per_image: Some(side),
            };
            let to = if matte { &out.matte } else { &out.mirror };
            ctx.queue
                .write_texture(at(to, level), bytes, layout, extent(side, side, 6));
        }
        // So that they are on their way now, not with the first picture.
        crate::submit(&ctx.queue, None);
    }
}

/// The bytes of the six faces of a cube of this side.
const fn bytes_of_level(side: u32) -> usize {
    (side * side * PIXEL * 6) as usize
}

fn at(texture: &wgpu::Texture, mip_level: u32) -> wgpu::TexelCopyTextureInfo<'_> {
    wgpu::TexelCopyTextureInfo {
        texture,
        mip_level,
        origin: wgpu::Origin3d::ZERO,
        aspect: wgpu::TextureAspect::All,
    }
}

/// Rows in a buffer start at multiples of this.
const fn padded(row: u32) -> u32 {
    row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
}

/// Writes the blurred cubes down once the card has made them. Nothing waits for that: it happens
/// when the card is next asked whether it is done.
fn keep(ctx: &GpuContext, out: &Surroundings, size: (u32, u32), store: Arc<Store>, name: Sum) {
    let side = side_for(size.0);
    let buffer_size = blurred(side)
        .map(|(.., side)| u64::from(padded(side * PIXEL)) * u64::from(side) * 6)
        .sum();
    let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("surroundings to keep"),
        size: buffer_size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = ctx.device.create_command_encoder(&Default::default());
    let mut offset = 0;
    for (matte, level, side) in blurred(side) {
        let row = padded(side * PIXEL);
        let from = if matte { &out.matte } else { &out.mirror };
        let to = wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset,
                bytes_per_row: Some(row),
                rows_per_image: Some(side),
            },
        };
        encoder.copy_texture_to_buffer(at(from, level), to, extent(side, side, 6));
        offset += u64::from(row) * u64::from(side) * 6;
    }
    crate::submit(&ctx.queue, Some(encoder.finish()));
    let mapped = buffer.clone();
    buffer.map_async(wgpu::MapMode::Read, .., move |result| {
        let (Ok(()), Ok(bytes)) = (result, mapped.get_mapped_range(..)) else {
            return;
        };
        let mut file = Vec::new();
        file.extend(size.0.to_le_bytes());
        file.extend(size.1.to_le_bytes());
        let mut rest = &bytes[..];
        for (.., side) in blurred(side) {
            let row = (side * PIXEL) as usize;
            let (level, after) = rest.split_at(padded(side * PIXEL) as usize * side as usize * 6);
            rest = after;
            for line in level.chunks(padded(side * PIXEL) as usize) {
                file.extend_from_slice(&line[..row]);
            }
        }
        store.write_down(name, file);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Environment;

    #[test]
    fn a_sun_that_creeps_along_is_painted_slowly() {
        let of = |angle: f32, light: f32| {
            let sun = [angle.cos(), angle.sin(), 0.0];
            (
                Environment::default().sky,
                sun,
                [[light, light * 0.5, 0.0], [0.0; 3]],
            )
        };
        let first = of(0.1, 2.0);
        assert!(is_much_like(&first, &first));
        assert!(is_much_like(&first, &of(0.101, 2.02)));
        assert!(!is_much_like(&first, &of(0.11, 2.0)));
        assert!(!is_much_like(&first, &of(0.1, 2.2)));
        // The moon comes out.
        let mut other = first;
        other.2[1] = [1e-3; 3];
        assert!(!is_much_like(&first, &other));
        let mut other = first;
        other.0.ambient *= 1.01;
        assert!(!is_much_like(&first, &other));
    }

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

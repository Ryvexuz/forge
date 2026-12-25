//! Device resources and the frame graph.
use super::describe::Projection;
use super::describe::{
    Frame, Instance, LightVolume, Material, Mesh, Surface, Vertex, World, is_finite,
};
use super::governor::Governor;
use super::grass::{self, Patch};
use super::light::{CASCADES, Cascade, MAP_SIZE, View, cascades, depth_range};
use super::pipelines::{
    COMPACT, DEPTH, DISTANCE, HDR, Layouts, OCCLUSION, Pipelines, SAMPLES, SHADOW,
};
use super::texture::{Texture, half, noise};
use super::timing::{GpuTimes, Part, Timer};
use super::{MAX_COVERS, MAX_LIGHTS, Vec3, dot, sub, unit};
use crate::{GpuContext, GpuError};
use bytemuck::{Pod, Zeroable, cast_slice};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use wgpu::util::{DeviceExt, TextureDataOrder};

const BLOOM_LEVELS: u32 = 5;
const NOISE_SIZE: usize = 256;

type Vec4 = [f32; 4];

/// Uniforms, in the order globals.wgsl declares them.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    view_proj: [f32; 16],
    shadow: [[f32; 16]; CASCADES],
    texels: Vec4,
    eye: Vec4,
    right: Vec4,
    up: Vec4,
    forward: Vec4,
    sun_dir: Vec4,
    sun_color: Vec4,
    zenith: Vec4,
    horizon: Vec4,
    below: Vec4,
    haze: Vec4,
    glow: Vec4,
    cloud: Vec4,
    ground: Vec4,
    fog: Vec4,
    air: Vec4,
    volume_origin: Vec4,
    volume_size: Vec4,
    post: Vec4,
    finish: Vec4,
    /// Position and range, colour and outer cosine, axis and cone slope, radius.
    lights: [[Vec4; 4]; MAX_LIGHTS],
}

/// Position, octahedral normal, texture coordinates, and the square root of colour and openness.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct PackedVertex {
    position: Vec3,
    normal: u32,
    uv: [f32; 2],
    color: u32,
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Pod, Zeroable)]
pub(super) struct PackedInstance {
    transform: [Vec4; 3],
    material: u32,
}

/// Centre and radius, then colour and cover.
pub(super) type PackedSprite = [f32; 8];

/// Six rows for the base surface and for each cover, then covers, translucency and opacity.
type PackedMaterial = [Vec4; 6 * (MAX_COVERS + 1) + 1];

pub(super) fn unorm8x4(v: Vec4) -> u32 {
    u32::from_le_bytes(v.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8))
}

/// Colours are stored as square roots, which spends the eight bits where the eye is sensitive.
pub(super) fn tint(color: Vec3, alpha: f32) -> u32 {
    let [r, g, b] = color.map(|c| c.max(0.0).sqrt());
    unorm8x4([r, g, b, alpha])
}

fn pack_vertex(v: &Vertex) -> PackedVertex {
    let n = unit(v.normal, [0.0, 1.0, 0.0]);
    let len = n[0].abs() + n[1].abs() + n[2].abs();
    let (mut x, mut z) = (n[0] / len, n[2] / len);
    if n[1] < 0.0 {
        (x, z) = ((1.0 - z.abs()).copysign(x), (1.0 - x.abs()).copysign(z));
    }
    let snorm = |v: f32| u32::from((v.clamp(-1.0, 1.0) * 32767.0).round() as i16 as u16);
    PackedVertex {
        position: v.position,
        normal: snorm(x) | snorm(z) << 16,
        uv: v.uv,
        color: tint(v.color, v.openness),
    }
}

fn pack_material(m: &Material) -> PackedMaterial {
    let mut out: PackedMaterial = Zeroable::zeroed();
    let with = |[x, y, z]: Vec3, w: f32| [x, y, z, w];
    let ramp = |span: Option<[f32; 2]>| match span {
        Some([from, to]) => {
            let width = to - from;
            [from, 1.0 / if width.abs() < 1e-4 { 1e-4 } else { width }]
        }
        None => [-1e9, 1.0],
    };
    let mut put = |slot: usize, s: &Surface, rule: [[f32; 2]; 2], ragged: f32| {
        let t = s.texture;
        let world = t.is_some_and(|t| t.projection == Projection::World);
        let [[a, b], [c, d]] = rule;
        out[slot * 6..slot * 6 + 6].copy_from_slice(&[
            with(s.base_color, t.map_or(-1.0, |t| t.index as f32)),
            with(
                s.accent.unwrap_or(s.base_color),
                t.map_or(1.0, |t| 1.0 / t.tile),
            ),
            with(s.emissive, s.emissive_below.unwrap_or(1e3)),
            [
                s.roughness,
                s.metallic,
                t.map_or(0.0, |t| t.relief),
                f32::from(u8::from(world)),
            ],
            [a, b, c, d],
            [ragged, 0.0, 0.0, 0.0],
        ]);
    };
    put(0, &m.surface, [[0.0; 2]; 2], 0.0);
    for (i, cover) in m.covers.iter().enumerate() {
        put(
            i + 1,
            &cover.surface,
            [ramp(cover.height), ramp(cover.slope)],
            cover.ragged,
        );
    }
    out[6 * (MAX_COVERS + 1)] = [
        m.covers.len() as f32,
        m.translucency.clamp(0.0, 1.0),
        m.opacity.clamp(0.0, 1.0),
        0.0,
    ];
    out
}

/// Bounding sphere around the middle of the bounding box.
fn bounds(points: impl Iterator<Item = Vec3> + Clone) -> (Vec3, f32) {
    let (lo, hi) = points.clone().fold(
        ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]),
        |(lo, hi): (Vec3, Vec3), p| {
            (
                std::array::from_fn(|k| lo[k].min(p[k])),
                std::array::from_fn(|k| hi[k].max(p[k])),
            )
        },
    );
    if lo[0] > hi[0] {
        return ([0.0; 3], 0.0);
    }
    let center: Vec3 = std::array::from_fn(|k| 0.5 * (lo[k] + hi[k]));
    let far = points
        .map(|p| dot(sub(p, center), sub(p, center)))
        .fold(0.0, f32::max);
    (center, far.sqrt())
}

/// Triangles in one of the two vertex buffers.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Mesh { first: u32, count: u32, base: i32 },
    Soup { first: u32, count: u32 },
}

impl Shape {
    const fn triangles(self) -> u64 {
        match self {
            Self::Mesh { count, .. } | Self::Soup { count, .. } => count as u64 / 3,
        }
    }
}

/// Something to draw, with its bounding sphere in the world.
#[derive(Clone, Copy)]
struct Item {
    shape: Shape,
    packed: PackedInstance,
    center: Vec3,
    radius: f32,
    /// Blended over the rest.
    glass: bool,
}

struct Batch {
    shape: Shape,
    instances: Range<u32>,
}

/// Groups equal shapes into instanced draws, appending their instances to `stream`.
fn batch<'a>(
    items: impl Iterator<Item = &'a Item>,
    stream: &mut Vec<PackedInstance>,
) -> Vec<Batch> {
    let mut items: Vec<_> = items.collect();
    items.sort_by_key(|item| match item.shape {
        Shape::Mesh { first, .. } => (0, first),
        Shape::Soup { first, .. } => (1, first),
    });
    append(items.into_iter(), stream)
}

/// Keeps the order of the items and merges only neighbours.
fn append<'a>(
    items: impl Iterator<Item = &'a Item>,
    stream: &mut Vec<PackedInstance>,
) -> Vec<Batch> {
    let mut out: Vec<Batch> = Vec::new();
    for item in items {
        // Chunks of one mesh that lie next to each other in the index buffer are one draw.
        if let (Some(last), Some(packed)) = (out.last_mut(), stream.last())
            && last.instances.len() == 1
            && *packed == item.packed
            && let (
                Shape::Mesh { first, count, base },
                Shape::Mesh {
                    first: next,
                    count: more,
                    base: same,
                },
            ) = (&mut last.shape, item.shape)
            && *base == same
            && *first + *count == next
        {
            *count += more;
            continue;
        }
        let at = stream.len() as u32;
        stream.push(item.packed);
        match out.last_mut() {
            Some(last) if last.shape == item.shape => last.instances.end = at + 1,
            _ => out.push(Batch {
                shape: item.shape,
                instances: at..at + 1,
            }),
        }
    }
    out
}

/// GPU side of a [`World`].
struct Loaded {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    /// Shape and bounding sphere of every chunk of every mesh.
    meshes: Vec<Vec<(Shape, Vec3, f32)>>,
    glass: Vec<bool>,
    items: Vec<Item>,
    grass: Option<wgpu::Buffer>,
    patches: Vec<Patch>,
    volume: [Vec4; 2],
    bindings: wgpu::BindGroup,
}

/// Everything sized to the target.
struct Targets {
    size: (u32, u32),
    /// Size of the scene before it is enlarged to `size`.
    inner: (u32, u32),
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    distance: wgpu::TextureView,
    occlusion: [wgpu::TextureView; 2],
    resolved: wgpu::TextureView,
    bloom: Vec<wgpu::TextureView>,
    frame: wgpu::BindGroup,
    distance_from: wgpu::BindGroup,
    occlusion_from: wgpu::BindGroup,
    blur_from: wgpu::BindGroup,
    resolve_from: wgpu::BindGroup,
    /// Reads the scene, then each bloom level.
    bloom_from: Vec<wgpu::BindGroup>,
    present_from: wgpu::BindGroup,
    overlay: Overlay,
}

/// The overlay's texture and what is in it, so that only rows that change are uploaded.
struct Overlay {
    texture: wgpu::Texture,
    shown: Vec<u8>,
    blank: bool,
}

impl Overlay {
    fn update(&mut self, queue: &wgpu::Queue, pixels: Option<&[u8]>) {
        let pitch = self.texture.width() as usize * 4;
        let rows = self.texture.height() as usize;
        let cleared;
        let pixels = match pixels {
            Some(pixels) => pixels,
            None if self.blank => return,
            None => {
                cleared = vec![0; self.shown.len()];
                &cleared
            }
        };
        let changed = |y: usize| {
            let row = y * pitch..(y + 1) * pitch;
            pixels[row.clone()] != self.shown[row]
        };
        let mut y = 0;
        while y < rows {
            if !changed(y) {
                y += 1;
                continue;
            }
            let first = y;
            while y < rows && changed(y) {
                y += 1;
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: first as u32,
                        z: 0,
                    },
                    ..self.texture.as_image_copy()
                },
                &pixels[first * pitch..y * pitch],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pitch as u32),
                    rows_per_image: None,
                },
                extent(self.texture.width(), (y - first) as u32, 1),
            );
        }
        self.shown.copy_from_slice(pixels);
        self.blank = false;
    }
}

/// A vertex buffer that is rewritten every frame and grows when it has to.
struct Stream {
    label: &'static str,
    buffer: Option<wgpu::Buffer>,
}

impl Stream {
    fn write<T: Pod>(&mut self, ctx: &GpuContext, items: &[T]) {
        let bytes: &[u8] = cast_slice(items);
        let size = bytes.len() as u64;
        if size == 0 {
            return;
        }
        if self.buffer.as_ref().is_none_or(|b| b.size() < size) {
            self.buffer = Some(ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(self.label),
                size: size.next_power_of_two().max(4096),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        if let Some(buffer) = &self.buffer {
            ctx.queue.write_buffer(buffer, 0, bytes);
        }
    }
}

/// How precisely light is stored between passes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Detail {
    /// Half floats. For captures, comparisons and graphics cards with memory of their own.
    #[default]
    Full,
    /// Half the memory traffic, at a precision that dither hides, and softer textures at grazing
    /// angles. For integrated graphics, which share memory with the CPU.
    Compact,
}

impl Detail {
    /// What a window on this adapter should use.
    #[must_use]
    pub fn suited_to(ctx: &GpuContext) -> Self {
        match ctx.adapter.get_info().device_type {
            wgpu::DeviceType::IntegratedGpu => Self::Compact,
            _ => Self::Full,
        }
    }
}

/// What the last frame drew.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneStats {
    /// Triangles in the lit pass, without shadows, grass and sprites.
    pub triangles: u64,
    /// Draw calls in every pass.
    pub draws: u32,
    /// Grass blades in view.
    pub blades: u32,
    /// How often [`SceneRenderer::load`] has uploaded a world.
    pub loads: u64,
}

/// Draws a [`World`] through the camera of a [`Frame`]. See the [module documentation](super).
pub struct SceneRenderer {
    pipelines: Pipelines,
    layouts: Layouts,
    globals: wgpu::Buffer,
    globals_only: wgpu::BindGroup,
    casters: Vec<(wgpu::Buffer, wgpu::BindGroup)>,
    shadow_all: wgpu::TextureView,
    shadow_layers: Vec<wgpu::TextureView>,
    clamped: wgpu::Sampler,
    tiled: wgpu::Sampler,
    shadow_cmp: wgpu::Sampler,
    noise: wgpu::TextureView,
    split_sum: wgpu::TextureView,
    loaded: Loaded,
    targets: Option<Targets>,
    instances: Stream,
    soups: Stream,
    sprites: Stream,
    /// The far cascade as it was last drawn.
    far_shadow: Option<Cascade>,
    timer: Option<Timer>,
    governor: Governor,
    stats: SceneStats,
    lost: Arc<Mutex<Option<String>>>,
    encodes_srgb: bool,
    /// Format of the scene before tone mapping.
    light: wgpu::TextureFormat,
    ctx: Arc<GpuContext>,
}

impl SceneRenderer {
    /// Builds every pipeline for targets of `format`, with an empty world.
    ///
    /// The renderer takes over the device's lost callback. Give it a context of its own when
    /// other code needs that callback too.
    pub fn new(
        ctx: Arc<GpuContext>,
        format: wgpu::TextureFormat,
        detail: Detail,
    ) -> Result<Self, GpuError> {
        let lost = Arc::new(Mutex::new(None));
        let seen = lost.clone();
        ctx.device.set_device_lost_callback(move |reason, message| {
            let mut slot = seen.lock().unwrap_or_else(PoisonError::into_inner);
            slot.get_or_insert(format!("{reason:?}: {message}"));
        });
        guarded(&ctx.clone(), || Self::build(ctx, format, detail, lost))
    }

    fn build(
        ctx: Arc<GpuContext>,
        format: wgpu::TextureFormat,
        detail: Detail,
        lost: Arc<Mutex<Option<String>>>,
    ) -> Self {
        let device = &ctx.device;
        let layouts = Layouts::new(device);
        let renderable = wgpu::Features::RG11B10UFLOAT_RENDERABLE;
        let compact = detail == Detail::Compact && ctx.features.contains(renderable);
        let light = if compact { COMPACT } else { HDR };
        let pipelines = Pipelines::new(device, &layouts, light, format);
        let uniform = |label, size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let globals = uniform("globals", size_of::<Globals>() as u64);
        let casters = (0..CASCADES)
            .map(|_| {
                let buffer = uniform("cascade", 64);
                let group = bind(
                    device,
                    "cascade",
                    &layouts.caster,
                    &[buffer.as_entire_binding()],
                );
                (buffer, group)
            })
            .collect();
        let shadow = device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            ..texture(
                "shadows",
                extent(MAP_SIZE, MAP_SIZE, CASCADES as u32),
                SHADOW,
                1,
            )
        });
        let shadow_layers = (0..CASCADES as u32)
            .map(|layer| {
                shadow.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: layer,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let sampler = |label, address, compare, anisotropy_clamp| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                address_mode_u: address,
                address_mode_v: address,
                address_mode_w: address,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                compare,
                anisotropy_clamp,
                ..Default::default()
            })
        };
        let edge = wgpu::AddressMode::ClampToEdge;
        let clamped = sampler("clamped", edge, None, 1);
        let upload = |descriptor: &wgpu::TextureDescriptor, bytes: &[u8]| {
            device
                .create_texture_with_data(
                    &ctx.queue,
                    descriptor,
                    TextureDataOrder::LayerMajor,
                    bytes,
                )
                .create_view(&Default::default())
        };
        let clouds = noise_mips();
        let noise = upload(
            &texture(
                "noise",
                extent(NOISE_SIZE as u32, NOISE_SIZE as u32, 1),
                wgpu::TextureFormat::R8Unorm,
                NOISE_SIZE.ilog2() + 1,
            ),
            &clouds,
        );
        let split_sum = upload(
            &texture(
                "split sum",
                extent(32, 32, 1),
                wgpu::TextureFormat::Rg16Float,
                1,
            ),
            cast_slice(&split_sum_table()),
        );
        let loaded = upload_world(&ctx, &layouts, &World::default());
        Self {
            globals_only: bind(
                device,
                "globals",
                &layouts.globals,
                &[globals.as_entire_binding()],
            ),
            globals,
            casters,
            shadow_all: shadow.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            }),
            shadow_layers,
            clamped,
            tiled: sampler(
                "tiled",
                wgpu::AddressMode::Repeat,
                None,
                if compact { 2 } else { 4 },
            ),
            shadow_cmp: sampler("shadow", edge, Some(wgpu::CompareFunction::LessEqual), 1),
            noise,
            split_sum,
            loaded,
            targets: None,
            instances: Stream {
                label: "instances",
                buffer: None,
            },
            soups: Stream {
                label: "soups",
                buffer: None,
            },
            sprites: Stream {
                label: "sprites",
                buffer: None,
            },
            far_shadow: None,
            timer: Timer::new(&ctx),
            governor: Governor::default(),
            stats: SceneStats::default(),
            lost,
            encodes_srgb: format.is_srgb(),
            light,
            pipelines,
            layouts,
            ctx,
        }
    }

    #[must_use]
    pub const fn context(&self) -> &Arc<GpuContext> {
        &self.ctx
    }

    #[must_use]
    pub const fn stats(&self) -> SceneStats {
        self.stats
    }

    /// The most recent finished GPU measurement, handed out once. Always `None` on adapters
    /// without timestamp queries.
    pub fn take_gpu_times(&mut self) -> Option<GpuTimes> {
        self.timer.as_mut().and_then(Timer::take)
    }

    /// Draws the scene at this share of the target's width and height, from 0.5 to 1, and enlarges
    /// it. The overlay stays at full size. Ends any budget.
    pub fn set_scale(&mut self, scale: f32) {
        self.governor = Governor::fixed(scale);
    }

    /// Lowers and raises the scale so that a frame takes at most `gpu_ms` on the GPU. Without
    /// timestamp queries the scale stays where it is.
    pub fn set_budget(&mut self, gpu_ms: f64) {
        self.governor = Governor::budget(gpu_ms);
    }

    /// The share of the target's width and height that the next frame is drawn at.
    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.governor.scale()
    }

    /// Why the device was lost, once it is. Nothing can be drawn on it any more.
    #[must_use]
    pub fn lost(&self) -> Option<String> {
        self.lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn check(&self) -> Result<(), GpuError> {
        self.lost()
            .map_or(Ok(()), |reason| Err(GpuError::DeviceLost(reason)))
    }

    /// Replaces the world. The previous one stays in place when this fails.
    pub fn load(&mut self, world: &World) -> Result<(), GpuError> {
        self.check()?;
        validate(world).map_err(GpuError::InvalidInput)?;
        self.loaded = guarded(&self.ctx, || upload_world(&self.ctx, &self.layouts, world))?;
        self.far_shadow = None;
        self.stats.loads += 1;
        Ok(())
    }

    /// Draws `frame` into `target`, which has to have the renderer's format and `size`.
    pub fn render(
        &mut self,
        frame: &Frame,
        target: &wgpu::TextureView,
        size: (u32, u32),
    ) -> Result<(), GpuError> {
        self.check()?;
        self.validate_frame(frame, size)?;
        let ctx = self.ctx.clone();
        guarded(&ctx, || self.draw(frame, target, size))?;
        self.check()
    }

    fn validate_frame(&self, frame: &Frame, (width, height): (u32, u32)) -> Result<(), GpuError> {
        let invalid = |message: String| Err(GpuError::InvalidInput(message));
        let limit = self.ctx.limits.max_texture_dimension_2d;
        if width == 0 || height == 0 || width.max(height) > limit {
            return invalid(format!("cannot render a {width}x{height} frame"));
        }
        if !is_finite(frame.camera.eye) || !is_finite(frame.camera.forward) {
            return invalid("camera is not finite".into());
        }
        if frame
            .overlay
            .is_some_and(|o| o.len() != width as usize * height as usize * 4)
        {
            return invalid(format!("overlay does not cover {width}x{height} pixels"));
        }
        for i in frame.instances {
            if i.mesh as usize >= self.loaded.meshes.len()
                || i.material as usize >= self.loaded.glass.len()
            {
                return invalid(format!("no mesh {} or material {}", i.mesh, i.material));
            }
        }
        for soup in frame.soups {
            if soup.material as usize >= self.loaded.glass.len() || soup.vertices.len() % 3 != 0 {
                return invalid(format!("bad soup of {} vertices", soup.vertices.len()));
            }
        }
        Ok(())
    }

    fn draw(&mut self, frame: &Frame, target: &wgpu::TextureView, size: (u32, u32)) {
        if let Some(times) = self.timer.as_mut().and_then(Timer::fresh) {
            self.governor.observe(times);
        }
        let share = f64::from(self.governor.scale());
        let inner = [size.0, size.1].map(|v| ((f64::from(v) * share).round() as u32).max(1));
        let inner = (inner[0], inner[1]);
        if self
            .targets
            .as_ref()
            .is_none_or(|t| (t.size, t.inner) != (size, inner))
        {
            // Free the previous set first. Two at once would double the peak.
            self.targets = None;
            self.targets = Some(self.create_targets(size, inner));
        }
        let Some(targets) = &mut self.targets else {
            return;
        };
        let loaded = &self.loaded;
        let queue = &self.ctx.queue;
        targets.overlay.update(queue, frame.overlay);

        // ---- What to draw ----
        let view = View::new(&frame.camera, size.0 as f32 / size.1 as f32);
        let mut moving: Vec<Item> = frame
            .instances
            .iter()
            .flat_map(|i| loaded.items(i))
            .collect();
        let mut soup_vertices: Vec<PackedVertex> = Vec::new();
        for soup in frame.soups.iter().filter(|s| !s.vertices.is_empty()) {
            let (center, radius) = bounds(soup.vertices.iter().map(|v| v.position));
            moving.push(Item {
                shape: Shape::Soup {
                    first: soup_vertices.len() as u32,
                    count: soup.vertices.len() as u32,
                },
                packed: pack_instance(&Instance::at(0, soup.material, [0.0; 3])),
                center,
                radius,
                glass: loaded.glass[soup.material as usize],
            });
            soup_vertices.extend(soup.vertices.iter().map(pack_vertex));
        }

        let sun = unit(frame.environment.sun.direction, [0.0, 1.0, 0.0]);
        let casts = |item: &&Item| !item.glass;
        let sphere = |item: &Item| (item.center, item.radius);
        let still = depth_range(loaded.items.iter().filter(casts).map(sphere), sun);
        let moved = depth_range(moving.iter().filter(casts).map(sphere), sun);
        let all = [still[0].min(moved[0]), still[1].max(moved[1])];
        let shadow_distance = frame.environment.sun.shadow_distance;
        let maps = cascades(&view, sun, shadow_distance, still, all);

        let mut stream = Vec::new();
        let last = CASCADES - 1;
        let shadow_draws: Vec<Option<Vec<Batch>>> = maps
            .iter()
            .enumerate()
            .map(|(i, map)| {
                if i == last && self.far_shadow == Some(*map) {
                    return None;
                }
                // The far map outlives the frame, so nothing that moves may appear in it.
                let moving = if i == last { &[][..] } else { &moving[..] };
                let items = loaded.items.iter().chain(moving);
                let inside = items
                    .filter(casts)
                    .filter(|i| map.holds(i.center, i.radius));
                Some(batch(inside, &mut stream))
            })
            .collect();
        self.far_shadow = Some(maps[last]);
        let visible = |item: &&Item| view.sees(item.center, item.radius);
        let items = || loaded.items.iter().chain(&moving).filter(visible);
        let solid = batch(items().filter(casts), &mut stream);
        let mut glass: Vec<&Item> = items().filter(|i| i.glass).collect();
        glass.sort_by(|a, b| {
            let depth = |i: &Item| dot(sub(i.center, view.eye), view.forward);
            depth(b).total_cmp(&depth(a))
        });
        let glass = append(glass.into_iter(), &mut stream);

        self.instances.write(&self.ctx, &stream);
        self.soups.write(&self.ctx, &soup_vertices);
        let sprites: Vec<PackedSprite> = frame
            .sprites
            .iter()
            .map(|s| {
                let ([x, y, z], [r, g, b]) = (s.position, s.color);
                [x, y, z, s.radius, r, g, b, s.cover.clamp(0.0, 1.0)]
            })
            .collect();
        self.sprites.write(&self.ctx, &sprites);
        let mut globals = pack_globals(
            frame,
            &view,
            sun,
            &maps,
            &loaded.volume,
            inner,
            self.encodes_srgb,
        );
        globals.finish[3] = f32::from(u8::from(inner != size));
        globals.forward[3] = f32::from(u8::from(self.light == COMPACT));
        queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&globals));
        for ((buffer, _), map) in self.casters.iter().zip(&maps) {
            queue.write_buffer(buffer, 0, cast_slice(&map.matrix));
        }

        // ---- Passes ----
        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("scene"),
            });
        if let Some(timer) = &mut self.timer {
            timer.begin();
        }
        let stamps = Timer::stamps(self.timer.as_ref());
        let p = &self.pipelines;
        let mut draws = 0;
        let mut draw_all = |pass: &mut wgpu::RenderPass, batches: &[Batch]| {
            let Some(instances) = &self.instances.buffer else {
                return;
            };
            pass.set_vertex_buffer(1, instances.slice(..));
            for b in batches {
                draws += 1;
                match (b.shape, &self.soups.buffer) {
                    (Shape::Mesh { first, count, base }, _) => {
                        pass.set_vertex_buffer(0, loaded.vertices.slice(..));
                        pass.set_index_buffer(loaded.indices.slice(..), wgpu::IndexFormat::Uint32);
                        pass.draw_indexed(first..first + count, base, b.instances.clone());
                    }
                    (Shape::Soup { first, count }, Some(soups)) => {
                        pass.set_vertex_buffer(0, soups.slice(..));
                        pass.draw(first..first + count, b.instances.clone());
                    }
                    (Shape::Soup { .. }, None) => {}
                }
            }
        };

        // The kept cascade goes first, so the pass that closes the timing always runs.
        let mut opens = true;
        for i in (0..CASCADES).rev() {
            let Some(batches) = &shadow_draws[i] else {
                continue;
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(depth_target(
                    &self.shadow_layers[i],
                    Some(1.0),
                    true,
                )),
                timestamp_writes: stamps.pass(Part::Shadow, opens, i == 0),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            opens = false;
            pass.set_pipeline(&p.shadow);
            pass.set_bind_group(0, &self.casters[i].1, &[]);
            draw_all(&mut pass, batches);
        }

        let shades = frame.environment.post.occlusion > 0.0;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("depth"),
                color_attachments: &[],
                depth_stencil_attachment: Some(depth_target(&targets.depth, Some(0.0), true)),
                timestamp_writes: stamps.pass(Part::Depth, true, !shades),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&p.depth);
            pass.set_bind_group(0, &self.globals_only, &[]);
            draw_all(&mut pass, &solid);
        }
        let full = |encoder: &mut wgpu::CommandEncoder,
                    label,
                    pipeline: &wgpu::RenderPipeline,
                    from: &wgpu::BindGroup,
                    to: &wgpu::TextureView,
                    timestamp_writes,
                    load| {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(color_target(to, load))],
                depth_stencil_attachment: None,
                timestamp_writes,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, from, &[]);
            pass.draw(0..3, 0..1);
        };
        let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
        let enc = &mut encoder;
        if shades {
            let [rough, smooth] = &targets.occlusion;
            full(
                enc,
                "distance",
                &p.distance,
                &targets.distance_from,
                &targets.distance,
                None,
                clear,
            );
            full(
                enc,
                "occlusion",
                &p.occlusion,
                &targets.occlusion_from,
                rough,
                None,
                clear,
            );
            let closes = stamps.pass(Part::Depth, false, true);
            full(
                enc,
                "occlusion blur",
                &p.blur,
                &targets.blur_from,
                smooth,
                closes,
                clear,
            );
        }

        let mut blades = 0;
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene"),
                color_attachments: &[Some(color_target(&targets.color, clear))],
                depth_stencil_attachment: Some(depth_target(&targets.depth, None, false)),
                timestamp_writes: stamps.pass(Part::Scene, true, true),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &targets.frame, &[]);
            pass.set_bind_group(1, &loaded.bindings, &[]);
            // Grass first: it hides ground that would be expensive to shade.
            if let Some(grass) = &loaded.grass {
                pass.set_pipeline(&p.blade);
                pass.set_vertex_buffer(0, grass.slice(..));
                for patch in &loaded.patches {
                    let away = sub(patch.center, view.eye);
                    let near = dot(away, away).sqrt() < grass::REACH_M + patch.radius;
                    if near && view.sees(patch.center, patch.radius) {
                        pass.draw(0..5, patch.blades.clone());
                        blades += patch.blades.len() as u32;
                    }
                }
            }
            pass.set_pipeline(&p.mesh);
            draw_all(&mut pass, &solid);
            pass.set_pipeline(&p.sky);
            pass.draw(0..3, 0..1);
            if !glass.is_empty() {
                pass.set_pipeline(&p.glass);
                draw_all(&mut pass, &glass);
            }
            if let (Some(buffer), false) = (&self.sprites.buffer, sprites.is_empty()) {
                pass.set_pipeline(&p.sprite);
                pass.set_vertex_buffer(0, buffer.slice(..));
                pass.draw(0..4, 0..sprites.len() as u32);
            }
        }

        let opens = stamps.pass(Part::Post, true, false);
        full(
            enc,
            "resolve",
            &p.resolve,
            &targets.resolve_from,
            &targets.resolved,
            opens,
            clear,
        );
        for (i, (from, to)) in targets.bloom_from.iter().zip(&targets.bloom).enumerate() {
            let pipeline = if i == 0 { &p.bright } else { &p.shrink };
            full(enc, "bloom down", pipeline, from, to, None, clear);
        }
        for i in (1..targets.bloom.len()).rev() {
            let (from, to) = (&targets.bloom_from[i + 1], &targets.bloom[i - 1]);
            full(enc, "bloom up", &p.grow, from, to, None, wgpu::LoadOp::Load);
        }
        let closes = stamps.pass(Part::Post, false, true);
        full(
            enc,
            "present",
            &p.present,
            &targets.present_from,
            target,
            closes,
            clear,
        );

        if let Some(timer) = &self.timer {
            timer.resolve(&mut encoder);
        }
        crate::submit(queue, Some(encoder.finish()));
        if let Some(timer) = &mut self.timer {
            timer.submitted();
        }
        let triangles = |b: &Batch| b.shape.triangles() * b.instances.len() as u64;
        self.stats = SceneStats {
            triangles: solid.iter().chain(&glass).map(triangles).sum(),
            draws,
            blades,
            loads: self.stats.loads,
        };
    }

    fn create_targets(&self, size: (u32, u32), inner: (u32, u32)) -> Targets {
        let device = &self.ctx.device;
        let attach = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let read = attach | wgpu::TextureUsages::TEXTURE_BINDING;
        let make = |label, size, format, samples, usage, mips| {
            device.create_texture(&wgpu::TextureDescriptor {
                sample_count: samples,
                usage,
                ..texture(label, size, format, mips)
            })
        };
        let view = |t: wgpu::Texture| t.create_view(&Default::default());
        let full = extent(inner.0, inner.1, 1);
        let half = extent(inner.0.div_ceil(2), inner.1.div_ceil(2), 1);
        let color = view(make("scene color", full, self.light, SAMPLES, read, 1));
        let depth = view(make("scene depth", full, DEPTH, SAMPLES, read, 1));
        let resolved = view(make("scene resolved", full, self.light, 1, read, 1));
        let distance = view(make("scene distance", half, DISTANCE, 1, read, 1));
        let occlusion = ["occlusion", "occlusion blurred"]
            .map(|label| view(make(label, half, OCCLUSION, 1, read, 1)));

        let mips = BLOOM_LEVELS.min(half.width.max(half.height).ilog2() + 1);
        let chain = make("bloom", half, self.light, 1, read, mips);
        let bloom: Vec<_> = (0..mips)
            .map(|level| {
                chain.create_view(&wgpu::TextureViewDescriptor {
                    base_mip_level: level,
                    mip_level_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let overlay = make(
            "overlay",
            extent(size.0, size.1, 1),
            wgpu::TextureFormat::Bgra8Unorm,
            1,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            1,
        );

        use wgpu::BindingResource::{Sampler, TextureView};
        let globals = self.globals.as_entire_binding();
        let overlay_view = overlay.create_view(&Default::default());
        let l = &self.layouts;
        Targets {
            size,
            inner,
            frame: bind(
                device,
                "frame",
                &l.frame,
                &[
                    globals.clone(),
                    Sampler(&self.clamped),
                    Sampler(&self.tiled),
                    Sampler(&self.shadow_cmp),
                    TextureView(&self.shadow_all),
                    TextureView(&self.noise),
                    TextureView(&self.split_sum),
                    TextureView(&occlusion[1]),
                ],
            ),
            occlusion_from: bind(
                device,
                "occlusion",
                &l.occlusion,
                &[globals.clone(), TextureView(&distance)],
            ),
            distance_from: bind(
                device,
                "distance",
                &l.distance,
                &[globals.clone(), TextureView(&depth)],
            ),
            blur_from: bind(
                device,
                "occlusion blur",
                &l.blur,
                &[TextureView(&occlusion[0])],
            ),
            resolve_from: bind(
                device,
                "resolve",
                &l.resolve,
                &[TextureView(&color), globals.clone()],
            ),
            bloom_from: std::iter::once(&resolved)
                .chain(&bloom)
                .map(|from| {
                    bind(
                        device,
                        "bloom",
                        &l.bloom,
                        &[TextureView(from), Sampler(&self.clamped)],
                    )
                })
                .collect(),
            present_from: bind(
                device,
                "present",
                &l.present,
                &[
                    globals,
                    TextureView(&resolved),
                    TextureView(&bloom[0]),
                    TextureView(&overlay_view),
                    Sampler(&self.clamped),
                ],
            ),
            // New textures read as zero, so an empty overlay is already on the GPU.
            overlay: Overlay {
                texture: overlay,
                shown: vec![0; size.0 as usize * size.1 as usize * 4],
                blank: true,
            },
            color,
            depth,
            distance,
            occlusion,
            resolved,
            bloom,
        }
    }
}

impl Loaded {
    fn items(&self, instance: &Instance) -> impl Iterator<Item = Item> {
        let t = instance.transform;
        let column = |k: usize| [t[0][k], t[1][k], t[2][k]];
        let [x, y, z] = [column(0), column(1), column(2)];
        let square = [x, y, z].map(|c| dot(c, c));
        let longest = square.into_iter().fold(0.0, f32::max);
        let skew = dot(x, y).abs() + dot(y, z).abs() + dot(z, x).abs();
        // Without shear the longest axis bounds the stretch. Otherwise their sum does.
        let stretch = if skew < 1e-3 * longest {
            longest
        } else {
            square.iter().sum()
        };
        let packed = pack_instance(instance);
        let glass = self.glass[instance.material as usize];
        let chunks = self.meshes[instance.mesh as usize].iter();
        chunks.map(move |&(shape, center, radius)| Item {
            shape,
            packed,
            center: std::array::from_fn(|r| {
                t[r][0] * center[0] + t[r][1] * center[1] + t[r][2] * center[2] + t[r][3]
            }),
            radius: radius * stretch.sqrt(),
            glass,
        })
    }
}

fn pack_instance(instance: &Instance) -> PackedInstance {
    PackedInstance {
        transform: instance.transform,
        material: instance.material,
    }
}

/// Runs GPU work and turns anything the device rejects into an error.
fn guarded<T>(ctx: &GpuContext, work: impl FnOnce() -> T) -> Result<T, GpuError> {
    let memory = ctx.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let invalid = ctx.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let out = work();
    let invalid = pollster::block_on(invalid.pop());
    let memory = pollster::block_on(memory.pop());
    match invalid.or(memory) {
        Some(error) => Err(GpuError::Rejected(error.to_string())),
        None => Ok(out),
    }
}

fn validate(world: &World) -> Result<(), String> {
    for (i, mesh) in world.meshes.iter().enumerate() {
        let count = mesh.vertices.len();
        if mesh.indices.len() % 3 != 0 || mesh.indices.iter().any(|&v| v as usize >= count) {
            return Err(format!(
                "mesh {i} has indices that do not form triangles of its vertices"
            ));
        }
        if !mesh
            .vertices
            .iter()
            .all(|v| is_finite(v.position) && is_finite(v.normal))
        {
            return Err(format!("mesh {i} has a vertex that is not finite"));
        }
    }
    for (i, m) in world.materials.iter().enumerate() {
        if m.covers.len() > MAX_COVERS {
            return Err(format!("material {i} has more than {MAX_COVERS} covers"));
        }
        for t in m
            .covers
            .iter()
            .map(|c| &c.surface)
            .chain([&m.surface])
            .filter_map(|s| s.texture)
        {
            if t.index as usize >= world.textures.len() || !(t.tile.is_finite() && t.tile > 0.0) {
                return Err(format!(
                    "material {i} uses texture {} at tile size {}",
                    t.index, t.tile
                ));
            }
        }
    }
    if world
        .textures
        .windows(2)
        .any(|t| t[0].size() != t[1].size())
    {
        return Err("textures of one world must share one size".into());
    }
    for i in &world.instances {
        if i.mesh as usize >= world.meshes.len() || i.material as usize >= world.materials.len() {
            return Err(format!(
                "instance uses missing mesh {} or material {}",
                i.mesh, i.material
            ));
        }
    }
    if let Some(LightVolume {
        size: [x, y, z],
        samples,
        spacing,
        ..
    }) = &world.light_volume
    {
        let count = u64::from(*x) * u64::from(*y) * u64::from(*z);
        if count == 0 || count != samples.len() as u64 || *spacing <= 0.0 {
            return Err(format!(
                "light volume of {x}x{y}x{z} has {} samples",
                samples.len()
            ));
        }
    }
    Ok(())
}

/// Splits a mesh that is both large and dense into cubes, so that a view or a shadow cascade only
/// draws the part it can see.
fn chunks_of(vertices: &[Vertex], indices: &[u32]) -> Vec<Vec<[u32; 3]>> {
    const SIDE_M: f32 = 16.0;
    const DENSE: usize = 2048;
    let tris = indices.as_chunks::<3>().0;
    let (_, radius) = bounds(vertices.iter().map(|v| v.position));
    if tris.len() < DENSE || radius < SIDE_M {
        return vec![tris.to_vec()];
    }
    let mut cells: BTreeMap<[i32; 3], Vec<[u32; 3]>> = BTreeMap::new();
    for tri in tris {
        let [a, b, c] = tri.map(|i| vertices[i as usize].position);
        let cell = std::array::from_fn(|k| ((a[k] + b[k] + c[k]) / (3.0 * SIDE_M)).floor() as i32);
        cells.entry(cell).or_default().push(*tri);
    }
    cells.into_values().collect()
}

fn upload_world(ctx: &GpuContext, layouts: &Layouts, world: &World) -> Loaded {
    let device = &ctx.device;
    let buffer = |label, bytes: &[u8], usage| {
        // Buffers cannot be empty.
        let contents = if bytes.is_empty() {
            &[0; 64][..]
        } else {
            bytes
        };
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents,
            usage,
        })
    };
    let mut vertices: Vec<PackedVertex> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut meshes = Vec::new();
    for Mesh {
        vertices: v,
        indices: i,
    } in &world.meshes
    {
        let base = vertices.len() as i32;
        let mut chunks = Vec::new();
        for tris in chunks_of(v, i) {
            let used = tris.iter().flatten().map(|&i| v[i as usize].position);
            let (center, radius) = bounds(used);
            let shape = Shape::Mesh {
                first: indices.len() as u32,
                count: tris.len() as u32 * 3,
                base,
            };
            chunks.push((shape, center, radius));
            indices.extend(tris.as_flattened());
        }
        meshes.push(chunks);
        vertices.extend(v.iter().map(pack_vertex));
    }

    let mut materials: Vec<PackedMaterial> = world.materials.iter().map(pack_material).collect();
    if materials.is_empty() {
        materials.push(pack_material(&Material::default()));
    }
    let materials = buffer(
        "materials",
        cast_slice(&materials),
        wgpu::BufferUsages::STORAGE,
    );

    let [colors, details] = texture_arrays(ctx, &world.textures);
    let none = LightVolume {
        origin: [0.0; 3],
        spacing: 1.0,
        size: [1; 3],
        samples: vec![[0.0; 4]],
    };
    let grid = world.light_volume.as_ref().unwrap_or(&none);
    let samples: Vec<[u16; 4]> = grid.samples.iter().map(|s| s.map(half)).collect();
    let [nx, ny, nz] = grid.size;
    let volume = device
        .create_texture_with_data(
            &ctx.queue,
            &wgpu::TextureDescriptor {
                dimension: wgpu::TextureDimension::D3,
                ..texture("light volume", extent(nx, ny, nz), HDR, 1)
            },
            TextureDataOrder::LayerMajor,
            cast_slice(&samples),
        )
        .create_view(&Default::default());
    let [ox, oy, oz] = grid.origin;
    let present = f32::from(u8::from(world.light_volume.is_some()));

    let (blades, patches) = grass::pack(&world.grass);
    let mut loaded = Loaded {
        vertices: buffer(
            "vertices",
            cast_slice(&vertices),
            wgpu::BufferUsages::VERTEX,
        ),
        indices: buffer("indices", cast_slice(&indices), wgpu::BufferUsages::INDEX),
        meshes,
        glass: world.materials.iter().map(|m| m.opacity < 1.0).collect(),
        items: Vec::new(),
        grass: (!blades.is_empty())
            .then(|| buffer("grass", cast_slice(&blades), wgpu::BufferUsages::VERTEX)),
        patches,
        volume: [
            [ox, oy, oz, 1.0 / grid.spacing],
            [nx as f32, ny as f32, nz as f32, present],
        ],
        bindings: bind(
            device,
            "world",
            &layouts.world,
            &[
                materials.as_entire_binding(),
                wgpu::BindingResource::TextureView(&colors),
                wgpu::BindingResource::TextureView(&details),
                wgpu::BindingResource::TextureView(&volume),
            ],
        ),
    };
    loaded.items = world
        .instances
        .iter()
        .flat_map(|i| loaded.items(i))
        .collect();
    loaded
}

/// Colour and detail arrays, one layer per texture.
fn texture_arrays(ctx: &GpuContext, textures: &[Texture]) -> [wgpu::TextureView; 2] {
    let size = textures.first().map_or(1, Texture::size) as u32;
    let mips = size.ilog2() + 1;
    let mut bytes = [Vec::new(), Vec::new()];
    // Mip chains are the slow part of a load, and every texture is independent.
    std::thread::scope(|scope| {
        let jobs: Vec<_> = textures.iter().map(|t| scope.spawn(|| t.mips())).collect();
        for job in jobs {
            let chains = job
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            for (bytes, chain) in bytes.iter_mut().zip(chains) {
                bytes.extend(chain.iter().flat_map(|level| level.as_flattened()));
            }
        }
    });
    if textures.is_empty() {
        bytes = [vec![255; 4], vec![128, 128, 255, 255]];
    }
    let formats = [
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Rgba8Unorm,
    ];
    let mut views = bytes.iter().zip(formats).map(|(bytes, format)| {
        let layers = extent(size, size, textures.len().max(1) as u32);
        ctx.device
            .create_texture_with_data(
                &ctx.queue,
                &texture("surfaces", layers, format, mips),
                TextureDataOrder::LayerMajor,
                bytes,
            )
            .create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            })
    });
    std::array::from_fn(|_| views.next().expect("two arrays"))
}

/// Broad tiling noise around one half with its mips, for clouds and colour variation.
fn noise_mips() -> Vec<u8> {
    let mut size = NOISE_SIZE;
    let mut level: Vec<f32> = (0..size * size)
        .map(|i| {
            let at = |v: usize| (v as f32 + 0.5) / size as f32;
            0.5 + 0.62 * noise::fbm(at(i % size), at(i / size), 5, 5, 1)
        })
        .collect();
    let mut out = Vec::new();
    loop {
        out.extend(
            level
                .iter()
                .map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8),
        );
        if size == 1 {
            return out;
        }
        let half = size / 2;
        level = (0..half * half)
            .map(|i| {
                let at = i / half * 2 * size + i % half * 2;
                0.25 * (level[at] + level[at + 1] + level[at + size] + level[at + size + 1])
            })
            .collect();
        size = half;
    }
}

/// Scale and bias on F0 for light from everywhere (Karis 2013), over roughness and N·V. The same
/// 32 by 32 table with 64 samples per entry as `domains/render/render/src/ibl.rs`.
fn split_sum_table() -> Vec<[u16; 2]> {
    const N: u32 = 32;
    const SAMPLES: u32 = 64;
    let mut table = Vec::with_capacity((N * N) as usize);
    for y in 0..N {
        let n_dot_v = (y as f32 / (N - 1) as f32).max(1e-3);
        let v = [(1.0 - n_dot_v * n_dot_v).sqrt(), 0.0, n_dot_v];
        for x in 0..N {
            let roughness = x as f32 / (N - 1) as f32;
            let alpha = (roughness * roughness).max(1e-4);
            let a2 = alpha * alpha;
            let lambda = |c: f32| (c * c * (1.0 - a2) + a2).sqrt();
            let (mut scale, mut bias) = (0.0, 0.0);
            for i in 0..SAMPLES {
                let (u, w) = (
                    i as f32 / SAMPLES as f32,
                    i.reverse_bits() as f32 / 4_294_967_296.0,
                );
                let cos_t = ((1.0 - w) / (1.0 + (a2 - 1.0) * w)).clamp(0.0, 1.0).sqrt();
                let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
                let (s, c) = (u * std::f32::consts::TAU).sin_cos();
                let h = [sin_t * c, sin_t * s, cos_t];
                let v_dot_h = dot(v, h);
                let n_dot_l = 2.0 * v_dot_h * h[2] - v[2];
                if n_dot_l > 0.0 && v_dot_h > 0.0 {
                    let visible = 0.5 / (n_dot_l * lambda(n_dot_v) + n_dot_v * lambda(n_dot_l));
                    let share = 4.0 * visible * n_dot_l * v_dot_h / h[2].max(1e-6);
                    let fresnel = (1.0 - v_dot_h).powi(5);
                    scale += (1.0 - fresnel) * share;
                    bias += fresnel * share;
                }
            }
            table.push([half(scale / SAMPLES as f32), half(bias / SAMPLES as f32)]);
        }
    }
    table
}

fn pack_globals(
    frame: &Frame,
    view: &View,
    sun: Vec3,
    maps: &[Cascade; CASCADES],
    volume: &[Vec4; 2],
    size: (u32, u32),
    encodes_srgb: bool,
) -> Globals {
    let with = |[x, y, z]: Vec3, w: f32| [x, y, z, w];
    let shown = |color: Vec3, w: f32| with(color.map(|c| c.max(0.0).powf(1.0 / 2.2)), w);
    let env = &frame.environment;
    let (sky, fog, post) = (&env.sky, &env.fog, &env.post);
    let [tan_x, tan_y] = view.tan;

    // Reversed infinite depth.
    let mut view_proj = [0.0; 16];
    for k in 0..3 {
        view_proj[k * 4] = view.right[k] / tan_x;
        view_proj[k * 4 + 1] = view.up[k] / tan_y;
        view_proj[k * 4 + 3] = view.forward[k];
    }
    view_proj[12] = -dot(view.eye, view.right) / tan_x;
    view_proj[13] = -dot(view.eye, view.up) / tan_y;
    view_proj[14] = view.near;
    view_proj[15] = -dot(view.eye, view.forward);

    let mut nearest: Vec<_> = frame.lights.iter().filter(|l| l.range > 0.0).collect();
    nearest.sort_by(|a, b| {
        let gap = |l: &super::PointLight| {
            let d = sub(l.position, view.eye);
            dot(d, d).sqrt() - l.range
        };
        gap(a).total_cmp(&gap(b))
    });
    nearest.truncate(MAX_LIGHTS);
    let mut lights = [[[0.0; 4]; 4]; MAX_LIGHTS];
    for (slot, l) in lights.iter_mut().zip(&nearest) {
        // Without a cone the bound is out of reach, so every direction is inside.
        let (axis, outer, slope) = l.cone.map_or(([0.0; 3], -2.0, 1.0), |c| {
            let (inner, outer) = (c.inner.cos(), c.outer.cos());
            (
                unit(c.direction, [0.0, -1.0, 0.0]),
                outer,
                1.0 / (inner - outer).max(1e-3),
            )
        });
        *slot = [
            with(l.position, l.range),
            with(l.color, outer),
            with(axis, slope),
            [l.radius.max(0.01), 0.0, 0.0, 0.0],
        ];
    }

    let clouds = sky.clouds.unwrap_or(super::Clouds {
        color: [0.0; 3],
        cover: 0.0,
    });
    Globals {
        view_proj,
        shadow: maps.map(|m| m.matrix),
        texels: [
            maps[0].texel,
            maps[1].texel,
            maps[2].texel,
            1.0 / MAP_SIZE as f32,
        ],
        eye: with(view.eye, frame.time),
        right: with(view.right.map(|v| v * tan_x), 2.0 * tan_y / size.1 as f32),
        up: with(view.up.map(|v| v * tan_y), view.near),
        forward: with(view.forward, 0.0),
        sun_dir: with(sun, 0.0),
        sun_color: with(env.sun.color, sky.disc),
        zenith: shown(sky.zenith, 0.0),
        horizon: shown(sky.horizon, 0.0),
        below: shown(sky.below, 0.0),
        haze: shown(sky.haze, 0.0),
        glow: shown(sky.glow, sky.glow_strength),
        cloud: shown(clouds.color, clouds.cover.clamp(0.0, 1.0)),
        ground: with(sky.ground, sky.ambient),
        fog: [
            fog.start,
            1.0 / fog.range.max(1e-3),
            fog.limit.clamp(0.0, 1.0),
            fog.falloff.max(0.0),
        ],
        air: [fog.floor, env.wind[0], env.wind[1], nearest.len() as f32],
        volume_origin: volume[0],
        volume_size: volume[1],
        post: [post.exposure, post.bloom, post.saturation, post.contrast],
        finish: [
            post.vignette,
            post.occlusion.clamp(0.0, 1.0),
            f32::from(u8::from(encodes_srgb)),
            0.0,
        ],
        lights,
    }
}

// ---- Descriptors --------------------------------------------------------------------------------

const fn extent(width: u32, height: u32, depth_or_array_layers: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers,
    }
}

const fn texture(
    label: &'static str,
    size: wgpu::Extent3d,
    format: wgpu::TextureFormat,
    mips: u32,
) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    }
}

fn color_target(
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPassColorAttachment<'_> {
    wgpu::RenderPassColorAttachment {
        view,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations {
            load,
            store: wgpu::StoreOp::Store,
        },
    }
}

fn depth_target(
    view: &wgpu::TextureView,
    clear: Option<f32>,
    keep: bool,
) -> wgpu::RenderPassDepthStencilAttachment<'_> {
    wgpu::RenderPassDepthStencilAttachment {
        view,
        depth_ops: Some(wgpu::Operations {
            load: clear.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
            store: if keep {
                wgpu::StoreOp::Store
            } else {
                wgpu::StoreOp::Discard
            },
        }),
        stencil_ops: None,
    }
}

fn bind(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::BindGroupLayout,
    resources: &[wgpu::BindingResource],
) -> wgpu::BindGroup {
    let entries: Vec<_> = (0..)
        .zip(resources)
        .map(|(binding, resource)| wgpu::BindGroupEntry {
            binding,
            resource: resource.clone(),
        })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_sum_conserves_energy_and_matches_known_ends() {
        let table = split_sum_table();
        let value = |bits: u16| {
            let e = i32::from(bits >> 10 & 31);
            if e == 0 {
                0.0
            } else {
                (1.0 + f32::from(bits & 1023) / 1024.0) * 2.0_f32.powi(e - 15)
            }
        };
        for [scale, bias] in &table {
            assert!(value(*scale) + value(*bias) < 1.01);
        }
        // A smooth surface seen head on reflects exactly F0.
        let [scale, bias] = table[31 * 32].map(value);
        assert!((scale - 1.0).abs() < 0.01 && bias < 0.01, "{scale} {bias}");
        // Fully rough and head on, D is 1/pi and visibility 0.5 / (1 + N.L), which integrates to
        // 1 - ln 2.
        let [scale, bias] = table[31 * 32 + 31].map(value);
        let exact = 1.0 - std::f32::consts::LN_2;
        assert!((scale + bias - exact).abs() < 0.01, "{scale} {bias}");
        assert!(bias < 0.01, "{bias}");
    }

    #[test]
    fn chunks_cover_a_mesh_and_neighbours_draw_together() {
        // A strip of cells 60 m long, dense enough to be split.
        let vertices: Vec<_> = (0..3002)
            .map(|i| {
                Vertex::new(
                    [(i / 2) as f32 * 0.04, 0.0, (i % 2) as f32],
                    [0.0, 1.0, 0.0],
                )
            })
            .collect();
        let indices: Vec<u32> = (0..3000).flat_map(|i| [i, i + 1, i + 2]).collect();
        let chunks = chunks_of(&vertices, &indices);
        assert_eq!(chunks.len(), 4);
        let mut all: Vec<_> = chunks.concat();
        all.sort_unstable();
        assert_eq!(all.as_flattened(), indices);
        assert_eq!(chunks_of(&vertices[..3], &[0, 1, 2]), [vec![[0, 1, 2]]]);

        let item = |first| Item {
            shape: Shape::Mesh {
                first,
                count: 6,
                base: 0,
            },
            packed: pack_instance(&Instance::at(0, 0, [0.0; 3])),
            center: [0.0; 3],
            radius: 1.0,
            glass: false,
        };
        // The chunk from 12 to 18 is out of view.
        let batches = batch([item(6), item(0), item(18)].iter(), &mut Vec::new());
        let drawn: Vec<_> = batches
            .iter()
            .map(|b| (b.shape.triangles(), b.instances.len()))
            .collect();
        assert_eq!(drawn, [(4, 1), (2, 1)]);
    }

    #[test]
    fn batches_merge_equal_shapes_and_cover_every_instance() {
        let shape = |first| Shape::Mesh {
            first,
            count: 3,
            base: 0,
        };
        let item = |first| Item {
            shape: shape(first),
            packed: pack_instance(&Instance::at(0, first, [0.0; 3])),
            center: [0.0; 3],
            radius: 1.0,
            glass: false,
        };
        let items = [item(3), item(0), item(3), item(0), item(6)];
        let mut stream = vec![pack_instance(&Instance::at(0, 99, [0.0; 3]))];
        let batches = batch(items.iter(), &mut stream);
        assert_eq!(batches.len(), 3);
        for b in &batches {
            let Shape::Mesh { first, .. } = b.shape else {
                unreachable!()
            };
            for i in b.instances.clone() {
                assert_eq!(stream[i as usize].material, first);
            }
        }
        assert_eq!(
            batches.iter().map(|b| b.instances.len()).sum::<usize>(),
            items.len()
        );
    }

    #[test]
    fn globals_match_the_shader_block() {
        let module =
            wgpu::naga::front::wgsl::parse_str(include_str!("../../shaders/scene/globals.wgsl"))
                .expect("globals.wgsl");
        let span = |name: &str| {
            module.types.iter().find_map(|(_, t)| match &t.inner {
                wgpu::naga::TypeInner::Struct { span, .. } if t.name.as_deref() == Some(name) => {
                    Some(*span as usize)
                }
                _ => None,
            })
        };
        assert_eq!(span("Globals"), Some(size_of::<Globals>()));
    }
}

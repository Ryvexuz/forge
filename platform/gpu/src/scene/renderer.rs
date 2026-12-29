//! Device resources and the frame graph.
use super::bounce::{self, Bounce};
use super::clouds::{Above, Clouds, Given, Weather};
use super::cover::Cover;
use super::decals::{CELL_WORDS, DECAL_BYTES, DecalPicture, DecalPictureId, Decals};
use super::decoded::PictureFile;
use super::describe::Projection;
use super::describe::{
    Air, Environment, Frame, Grade, Instance, LightVolume, Material, Mesh, Surface, Vertex, World,
    is_finite,
};
use super::eyes::{self, Eyes};
use super::figures::Figures;
use super::focus::{Lens, Sharp, focused};
use super::glows;
use super::governor::{Governor, Rays};
use super::grade::{self, Lookup};
use super::graphs::{GraphId, GraphPicture, GraphState};
use super::grass::{self, Grass, Meadow};
use super::ground::{Ground, GroundBatch, GroundId, Grounds, Region};
use super::hiding::{self, Far, Hiding};
use super::keep::{Again, Fresh, Kept, PackedShift, Rect, Shift, Still, around, gathered, named};
use super::lamps::{
    self, Cells, LAMP_LAYERS, LampShadows, MAX_TILES, PackedLight, PackedTile, Shading,
};
use super::levels::Sight;
use super::light::{
    CASCADES, Cascade, Followed, MAP_SIZE, PARALLEL_REACH_M, View, cascades, depth_range,
    one_cascade,
};
use super::loading::{LoadedModel, ModelLoader};
use super::marks::{Canvas, Marks, Mask, covered};
use super::mirrors::{Mirrors, ROUGHEST};
use super::mist;
use super::model::{Model, half_box, pack_direction, sphere, stretch, turned_box};
use super::models::{Drawn, From, ModelBatch, ModelId, Models, Order, Placement, Shelved, Tailor};
use super::particles::{Cloud, Layer, Particles, PictureId, Scene};
use super::pieces::Sought;
use super::pipelines::{
    COMPACT, DEPTH, DISTANCE, Each, HDR, Layouts, ModelPipelines, OCCLUSION, Pipelines, Rare,
    SHADOW, Sampling, Stage, Task, When, do_all, source, without,
};
use super::plants;
use super::quick::Mixed;
use super::shutter::{Moving, Shutter, smeared};
use super::sizes::Gaze;
use super::sky::Atmosphere;
use super::surroundings::{Blurrer, Painted, Panorama, SkyLight, Surroundings, is_much_like};
use super::temporal::{FINER, Temporal, Turns};
use super::texture::{Texture, half, noise};
use super::timing::{GpuTimes, Part, Timer};
use super::water::{Basin, Waters};
use super::wide::{LoadedTile, TileLoader, WideGround, WideTile};
use super::{
    Backdrop, Display, MAX_COVERS, MAX_LIGHTS, PointLight, Quality, Sky, Smoothing, Sun, Vec3, dot,
    sub, unit,
};
use crate::{GpuContext, GpuError};
use bytemuck::{Pod, Zeroable, cast_slice};
use foundation::file_bytes::FileBytes;
use materials::Compiled;
use picture_blocks::Store;
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;
use threads::Later;
use wgpu::util::{DeviceExt, TextureDataOrder};

/// The widest has a pixel for 128 by 128, so glare fades over a third of the picture.
const BLOOM_LEVELS: u32 = 7;
const NOISE_SIZE: usize = 256;
/// How often in a row a picture stays the same before it is drawn at full size. A hand that turns
/// the view pauses for less.
const STAYS: u32 = 8;

type Vec4 = [f32; 4];

/// What passes before the scene pass have found, as far as there are any.
type Near<'a> = (
    Option<&'a bounce::Nearby>,
    Option<&'a Mirrors>,
    Option<&'a mist::Cells>,
    Option<&'a bounce::Glances>,
    Option<&'a Above>,
);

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
    tint: Vec4,
    fog: Vec4,
    air: Vec4,
    volume_origin: Vec4,
    volume_size: Vec4,
    post: Vec4,
    finish: Vec4,
    lens: Vec4,
    surround: Vec4,
    cells: Vec4,
    decals: Vec4,
    probes: [Vec4; 3],
    bounced: Vec4,
    before: [f32; 16],
    shift: Vec4,
    past: Vec4,
    mirrors: Vec4,
    mist: Vec4,
    eyes: Vec4,
    clouds: [Vec4; 5],
    grade: [Vec4; 6],
    outlooks: [Vec4; 2],
    moon: [Vec4; 5],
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
    PackedVertex {
        position: v.position,
        normal: pack_direction(v.normal),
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

/// What the shaders of a shadow map know of it.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Caster {
    matrix: [f32; 16],
    /// Seconds, and the wind along x and z, both still where the map outlives the frame. Then the
    /// seconds in every map.
    air: Vec4,
    /// Of the picture, or the direction to it and how far away it looks for a parallel view.
    eye: Vec4,
}

/// How many triangles of still models there are at least where the nearest shadow map keeps them. To put
/// it together again takes as long as to draw about so many.
const KEPT_NEAR: u64 = 50_000;

/// What to do with a shadow map of the sun, one that keeps what stands still or one that keeps nothing.
struct Moved {
    keeps: bool,
    shift: Option<Shift>,
    /// Where still things are drawn again, and which.
    fresh: Vec<(Rect, Casters)>,
    /// Where it is put together again from what stands still and what does not.
    mixed: Vec<Rect>,
    /// What does not stand still, or all of it where nothing is kept.
    movers: Casters,
}

impl Moved {
    /// Whether anything is drawn into it.
    fn changes(&self) -> bool {
        !self.keeps || self.shift.is_some() || !self.fresh.is_empty() || !self.mixed.is_empty()
    }
}

/// Room for a copy of each shadow map of a lamp, with only what stands still in it.
struct StillLamps {
    layers: [wgpu::TextureView; LAMP_LAYERS],
    /// For the pipeline that copies them.
    groups: [wgpu::BindGroup; LAMP_LAYERS],
}

impl StillLamps {
    fn new(ctx: &GpuContext, layouts: &Layouts) -> Self {
        let layers = std::array::from_fn(|_| still_layer(&ctx.device));
        let shift = shift_buffer(&ctx.device);
        let nowhere = Shift::NONE.packed(MAP_SIZE);
        ctx.queue
            .write_buffer(&shift, 0, bytemuck::bytes_of(&nowhere));
        let groups = std::array::from_fn(|i| {
            let from = wgpu::BindingResource::TextureView(&layers[i]);
            let entries = [shift.as_entire_binding(), from];
            bind(&ctx.device, "kept shadows", &layouts.kept, &entries)
        });
        Self { layers, groups }
    }
}

fn still_layer(device: &wgpu::Device) -> wgpu::TextureView {
    let still = device.create_texture(&wgpu::TextureDescriptor {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        ..texture("still shadows", extent(MAP_SIZE, MAP_SIZE, 1), SHADOW, 1)
    });
    still.create_view(&Default::default())
}

fn shift_buffer(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("shift"),
        size: size_of::<PackedShift>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// What casts a shadow in one shadow map.
#[derive(Default)]
struct Casters {
    world: Vec<Batch>,
    models: Vec<ModelBatch>,
    plants: Vec<ModelBatch>,
    ground: Vec<GroundBatch>,
}

/// The shape that gets one outline.
struct Outlined {
    /// All parts, and the same again for those that are seen.
    models: [Vec<ModelBatch>; 2],
    world: Vec<Batch>,
    /// Pixels that it can touch.
    area: [u32; 4],
}

/// Triangles in one of the two vertex buffers.
#[derive(Clone, Copy, PartialEq, Hash)]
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
    /// Half the size of a box around the center.
    half: Vec3,
    /// Blended over the rest.
    glass: bool,
}

impl Item {
    /// Names what its shadow looks like, in the given frame.
    fn sign(&self, frame: u64, hash: &mut impl Hasher) {
        if let Shape::Soup { .. } = self.shape {
            // Different in every frame.
            frame.hash(hash);
        }
        self.shape.hash(hash);
        hash.write(cast_slice(self.packed.transform.as_flattened()));
    }
}

struct Batch {
    shape: Shape,
    instances: Range<u32>,
}

/// What covers more texels than this in the shadow map of a lamp is looked at joint by joint.
const LARGE_IN_A_MAP: u64 = 64 * 64;

/// So many draws take a thread about as long to hand to the driver as to wake it takes several times over.
const WORTH_A_THREAD: u32 = 120;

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
    meshes: Vec<Vec<(Shape, Vec3, f32, Vec3)>>,
    glass: Vec<bool>,
    items: Vec<Item>,
    /// What bounced light meets of each mesh, and in which colour and glow for each material. Nothing
    /// for one that light passes through.
    traced: Vec<Option<Arc<bounce::Shape>>>,
    tones: Vec<Option<[Vec3; 2]>>,
    placed: Vec<Instance>,
    grass: Vec<Meadow>,
    volume: [Vec4; 2],
    bindings: wgpu::BindGroup,
}

/// What targets are made for. With anything else they have to be made anew.
#[derive(Clone, Copy, PartialEq)]
struct Shown {
    size: (u32, u32),
    /// Size of the scene before it is enlarged to `size`.
    inner: (u32, u32),
    sampling: Sampling,
    /// Whether [`Targets::frame`] reads the panorama or the painted sky.
    surrounded: bool,
    /// Whether smooth surfaces mirror what stands around.
    mirrored: bool,
    /// Whether they have rays of their own for that.
    glances: bool,
    /// Cells of the air across the picture, or none.
    columns: u32,
    /// Whether there are clouds with depth to be seen.
    clouded: bool,
}

/// Leads to a last picture at full size where a budget lowered the scale.
#[derive(Clone, Copy, Default)]
struct Rest {
    /// The last picture is smaller than it could be.
    rough: bool,
    /// How often in a row it would have been drawn again.
    stayed: u32,
    /// The next picture is the last one again.
    full: bool,
}

/// Everything sized to the target.
struct Targets {
    shown: Shown,
    color_texture: wgpu::Texture,
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    /// How far things are in the last picture.
    far: Far,
    distance: wgpu::TextureView,
    occlusion: [wgpu::TextureView; 2],
    /// What the samples add up to when each picture stands alone.
    resolved: Option<wgpu::TextureView>,
    bloom: Vec<wgpu::TextureView>,
    /// The scene without what lets light through, once something does.
    behind: Option<(wgpu::Texture, wgpu::TextureView)>,
    /// Once there is an outline.
    mask: Option<Mask>,
    /// For particles at full and at half size, once there are any.
    layers: [Option<Layer>; 2],
    /// For each of the two sets of pictures with light nearby, and which of them this frame reads.
    frame: [wgpu::BindGroup; 2],
    now: usize,
    /// The same for passes that make what `frame` reads.
    before: wgpu::BindGroup,
    /// Bounced light, while there is any.
    nearby: Option<bounce::Nearby>,
    /// What smooth surfaces mirror, while they do.
    mirrors: Option<Mirrors>,
    mist: Option<mist::Cells>,
    /// Clouds with depth as this picture shows them.
    above: Option<Above>,
    /// What rays find for them, and as `before` with what they mirror of the picture itself.
    glances: Option<bounce::Glances>,
    glancing: wgpu::BindGroup,
    distance_from: wgpu::BindGroup,
    occlusion_from: wgpu::BindGroup,
    blur_from: wgpu::BindGroup,
    resolve_from: wgpu::BindGroup,
    /// Reads the finished scene, for each of the textures where it may be.
    bright_from: Vec<wgpu::BindGroup>,
    present_from: Vec<wgpu::BindGroup>,
    /// Reads each bloom level.
    bloom_from: Vec<wgpu::BindGroup>,
    /// What it takes for pictures to add up.
    turns: Option<Turns>,
    /// For the shape of an outline.
    shape_from: Option<wgpu::BindGroup>,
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
pub(super) struct Stream {
    label: &'static str,
    usage: wgpu::BufferUsages,
    pub buffer: Option<wgpu::Buffer>,
}

impl Stream {
    pub(super) const fn new(label: &'static str) -> Self {
        let usage = wgpu::BufferUsages::VERTEX.union(wgpu::BufferUsages::STORAGE);
        Self {
            label,
            usage,
            buffer: None,
        }
    }

    /// The same for what the card writes and draws from.
    pub(super) const fn indirect(label: &'static str) -> Self {
        Self {
            label,
            usage: wgpu::BufferUsages::STORAGE
                .union(wgpu::BufferUsages::INDIRECT)
                .union(wgpu::BufferUsages::COPY_SRC),
            buffer: None,
        }
    }

    /// The same for what shaders read as uniforms.
    pub(super) const fn uniform(label: &'static str) -> Self {
        Self {
            label,
            usage: wgpu::BufferUsages::UNIFORM,
            buffer: None,
        }
    }

    pub(super) fn write<T: Pod>(&mut self, ctx: &GpuContext, items: &[T]) {
        self.write_parts(ctx, &[cast_slice(items)]);
    }

    /// One after the other. Their lengths have to be multiples of four.
    pub(super) fn write_parts(&mut self, ctx: &GpuContext, parts: &[&[u8]]) {
        let size = parts.iter().map(|part| part.len() as u64).sum::<u64>();
        if size == 0 {
            return;
        }
        if self.buffer.as_ref().is_none_or(|b| b.size() < size) {
            self.buffer = Some(ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(self.label),
                size: size.next_power_of_two().max(4096),
                usage: self.usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        if let Some(buffer) = &self.buffer {
            let mut at = 0;
            for part in parts {
                ctx.queue.write_buffer(buffer, at, part);
                at += part.len() as u64;
            }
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
    /// Copies of [`super::Stand`]s in view.
    pub plants: u32,
    /// Shadow maps of local lights that were drawn. The others stayed as they were.
    pub lamp_maps: u32,
    /// Shadow maps of the sun that something was drawn to.
    pub sun_maps: u32,
    /// Whether one half of the pixels kept the light that the last frame had found for them.
    pub light_kept: bool,
    /// Things nearby that light goes through and does not bounce off, because the card has no room for them.
    pub left_out: u32,
    /// How often [`SceneRenderer::load`] has uploaded a world.
    pub loads: u64,
    /// Shaders that would draw the same faster are still being compiled.
    pub compiling: bool,
    /// Decals and pieces of tracks in view.
    pub decals: u32,
    /// Points of tracks that went to the graphics card for this frame.
    pub track_points: u32,
}

/// Draws a [`World`] through the camera of a [`Frame`]. See the [module documentation](super).
pub struct SceneRenderer {
    pipelines: Each<Pipelines>,
    /// Makes those for the way of smoothing that is wanted next, while pictures go on with the old one.
    next: (Tailor, Option<Sampling>),
    layouts: Layouts,
    globals: wgpu::Buffer,
    /// What figures keep light from, see figures.rs.
    figures: wgpu::Buffer,
    globals_only: wgpu::BindGroup,
    /// The same without the move of the samples, for marks on the finished picture.
    steady: wgpu::Buffer,
    /// Where pictures add up, while they do.
    temporal: Option<Temporal>,
    stills: bool,
    /// See [`Self::fit_pictures`].
    fits: bool,
    /// The matrix of each shadow map that is drawn. There are more when more had to be drawn.
    casters: Vec<(wgpu::Buffer, wgpu::BindGroup)>,
    /// All lights, which of them each cell of the view needs, and their shadow maps.
    lights: [wgpu::Buffer; 3],
    /// All decals in view and the points of tracks.
    decal_rows: wgpu::Buffer,
    decals: Decals,
    lamp_shadows: LampShadows,
    shadow_all: wgpu::TextureView,
    shadow_layers: Vec<wgpu::TextureView>,
    clamped: wgpu::Sampler,
    tiled: wgpu::Sampler,
    shadow_cmp: wgpu::Sampler,
    noise: wgpu::TextureView,
    split_sum: wgpu::TextureView,
    loaded: Loaded,
    models: Models,
    grass: Grass,
    grounds: Grounds,
    bounce: Bounce,
    mist: mist::Air,
    eyes: Eyes,
    lens: Option<Lens>,
    shutter: Option<Shutter>,
    marks: Marks,
    waters: Waters,
    particles: Particles,
    quality: Quality,
    waits: bool,
    blurrer: Blurrer,
    painted: Painted,
    /// Memory for `instances` and `placements` before they go to the card.
    spare: (Vec<PackedInstance>, Vec<Placement>),
    /// What the plants of the last picture were drawn with.
    shapes: Option<plants::Shapes>,
    atmosphere: Atmosphere,
    clouds: Clouds,
    cover: Cover,
    /// The sky, the direction of the sun, and the light of that and the moon that are in `painted`.
    painted_as: Option<SkyLight>,
    panorama: Option<Surroundings>,
    /// The table for finished colours, and whether somebody has set it.
    lookup: (wgpu::TextureView, bool),
    /// Something to read in place of [`Targets::behind`].
    nothing: wgpu::TextureView,
    /// The same for whole numbers.
    no_numbers: wgpu::TextureView,
    targets: Option<Targets>,
    instances: Stream,
    placements: Stream,
    pieces: Stream,
    hiding: Hiding,
    soups: Stream,
    sprites: Stream,
    /// Where the sun was for each of its shadow maps.
    followed: Followed,
    /// What they hold of still things.
    kept: [Kept; CASCADES],
    /// The first two without what moves, and room to move one of the maps on. They change places.
    still_layers: [wgpu::TextureView; CASCADES],
    /// The same for lamps, once something moves in their light.
    still_lamps: Option<StillLamps>,
    /// Where things moved over the first two in the last frame.
    crossed: [Vec<Rect>; CASCADES - 1],
    /// None, and that of each map.
    shifts: [wgpu::Buffer; CASCADES + 1],
    timer: Option<Timer>,
    governor: Governor,
    rays: Rays,
    rest: Rest,
    /// How many there were.
    frames: u64,
    /// When the last picture began.
    begun: Option<std::time::Instant>,
    stats: SceneStats,
    format: wgpu::TextureFormat,
    /// Format of the scene before tone mapping.
    light: wgpu::TextureFormat,
    ctx: Arc<GpuContext>,
}

impl SceneRenderer {
    /// Builds every pipeline for targets of `format`, with an empty world.
    pub fn new(
        ctx: Arc<GpuContext>,
        format: wgpu::TextureFormat,
        detail: Detail,
    ) -> Result<Self, GpuError> {
        guarded(&ctx.clone(), || Self::build(ctx, format, detail))
    }

    fn build(ctx: Arc<GpuContext>, format: wgpu::TextureFormat, detail: Detail) -> Self {
        let device = &ctx.device;
        let layouts = Layouts::new(device);
        let renderable = wgpu::Features::RG11B10UFLOAT_RENDERABLE;
        let compact = detail == Detail::Compact && ctx.features.contains(renderable);
        let light = if compact { COMPACT } else { HDR };
        let uniform = |label, size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let globals = uniform("globals", size_of::<Globals>() as u64);
        let lights = [
            (MAX_LIGHTS * size_of::<PackedLight>()) as u64,
            CELL_WORDS * 4,
            (MAX_TILES * size_of::<PackedTile>()) as u64,
        ];
        let stored = |label, size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let lights = lights.map(|size| stored("lights", size));
        let shadow = device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            ..texture(
                "shadows",
                extent(MAP_SIZE, MAP_SIZE, (CASCADES + LAMP_LAYERS) as u32),
                SHADOW,
                1,
            )
        });
        let shadow_layers = (0..(CASCADES + LAMP_LAYERS) as u32)
            .map(|layer| {
                shadow.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: layer,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let still_layers = std::array::from_fn(|_| still_layer(device));
        let shifts = std::array::from_fn(|_| shift_buffer(device));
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
                wgpu::TextureFormat::Rgba16Float,
                1,
            ),
            cast_slice(&split_sum_table()),
        );
        let nothing = upload(&texture("nothing", extent(1, 1, 1), HDR, 1), &[0; 8]);
        let numbers = texture("no numbers", extent(1, 1, 1), bounce::WISHES, 1);
        let no_numbers = upload(&numbers, &[0; 16]);
        let loaded = upload_world(&ctx, &layouts, &World::default(), Vec::new());
        let anisotropy = if compact { 2 } else { 4 };
        let models = ModelPipelines::new(device, &layouts, light);
        let text = |name| source(Sampling::Four, name);
        let blurrer = Blurrer::new(
            device,
            &text("surroundings"),
            &text("sky parts"),
            globals.clone(),
        );
        let quality = Quality::HIGH;
        models.set_sampling(sampling_of(quality, false));
        let loader = ModelLoader::new(&ctx, &layouts, models, anisotropy);
        let atmosphere = Atmosphere::new(&ctx, &text("sky"));
        Self {
            steady: uniform("steady globals", size_of::<Globals>() as u64),
            temporal: None,
            stills: false,
            fits: false,
            globals_only: bind(
                device,
                "globals",
                &layouts.globals,
                &[globals.as_entire_binding()],
            ),
            globals,
            figures: uniform("figures", size_of::<Figures>() as u64),
            casters: Vec::new(),
            lights,
            lamp_shadows: LampShadows::default(),
            shadow_all: shadow.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            }),
            shadow_layers,
            decal_rows: stored("decals", DECAL_BYTES),
            decals: Decals::new(device),
            clamped,
            tiled: sampler("tiled", wgpu::AddressMode::Repeat, None, anisotropy),
            shadow_cmp: sampler("shadow", edge, Some(wgpu::CompareFunction::LessEqual), 1),
            noise,
            split_sum,
            loaded,
            models: Models::new(device, loader, &text("pose"), &text("pieces")),
            grass: Grass::new(&ctx.device),
            grounds: Grounds::default(),
            bounce: Bounce::new(device),
            mist: mist::Air::new(device),
            eyes: Eyes::new(device),
            lens: None,
            shutter: None,
            marks: Marks::new(format),
            waters: Waters::default(),
            particles: Particles::new(light),
            painted: blurrer.blank(&ctx, atmosphere.picture()),
            atmosphere,
            clouds: Clouds::new(&ctx.device),
            cover: Cover::new(&ctx.device),
            painted_as: None,
            shapes: None,
            spare: Default::default(),
            panorama: None,
            lookup: (Lookup::plain().upload(&ctx), false),
            blurrer,
            quality,
            waits: false,
            nothing,
            no_numbers,
            targets: None,
            instances: Stream::new("instances"),
            placements: Stream::new("placements"),
            pieces: Stream::new("ground pieces"),
            hiding: Hiding::new(device),
            soups: Stream::new("soups"),
            sprites: Stream::new("sprites"),
            followed: Followed::default(),
            kept: Default::default(),
            still_layers,
            still_lamps: None,
            crossed: Default::default(),
            shifts,
            timer: Timer::new(&ctx),
            governor: Governor::default(),
            rays: Rays::default(),
            rest: Rest::default(),
            frames: 0,
            begun: None,
            stats: SceneStats::default(),
            format,
            light,
            pipelines: Each::default(),
            next: Default::default(),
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

    /// Which costly parts to draw. All of them at first.
    pub fn set_quality(&mut self, quality: Quality) {
        if quality != self.quality {
            self.find_anew();
        }
        self.quality = quality;
        // Models that are loaded from now on get ready for that.
        let sampling = sampling_of(quality, self.stills);
        self.models.pipelines().set_sampling(sampling);
        self.models.loader.limit_pictures(quality.pictures);
        let fits = self.fits && !self.stills;
        self.models.loader.fit(fits.then_some(quality.picture_room));
    }

    /// Whether every picture stands alone, as those of a [`super::SceneCapture`] do. Then
    /// [`Smoothing::Temporal`] does not count. It takes a sequence of pictures of one thing, each a
    /// moment after the last.
    pub fn set_stills(&mut self, stills: bool) {
        self.stills = stills;
        self.set_quality(self.quality);
    }

    /// Whether a frame waits for the shaders that draw it fastest. Otherwise, as at first, they are
    /// compiled on the side when the lamps or the quality change, and general ones that are slower
    /// and may round differently draw until then. A [`super::SceneCapture`] waits, so that its
    /// images do not depend on how fast that goes.
    pub const fn set_wait_for_shaders(&mut self, wait: bool) {
        self.waits = wait;
    }

    /// Lowers and raises the scale so that a frame takes at most `gpu_ms` on the GPU. Looking for bounced
    /// light takes a quarter of that at most, or more while a picture of full size leaves the time for it:
    /// where rays cost much there are fewer, and light gets everywhere later. Without timestamp queries all
    /// stays as it is.
    pub fn set_budget(&mut self, gpu_ms: f64) {
        self.governor = Governor::budget(gpu_ms);
    }

    /// Call this in place of [`Self::render`] while the picture would stay the same. After a few
    /// times it is `true`: draw it once more. A budget may have lowered the scale, but a picture
    /// that stays has all the time it needs, so that one is drawn at full size.
    pub const fn stays(&mut self) -> bool {
        if self.rest.rough {
            self.rest.stayed += 1;
            self.rest.full = self.rest.stayed == STAYS;
        }
        self.rest.full
    }

    /// Whether a budget made the last picture smaller than it is shown. [`Self::stays`] ends that.
    #[must_use]
    pub const fn is_rough(&self) -> bool {
        self.rest.rough
    }

    /// The share of the target's width and height that the next frame is drawn at.
    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.governor.scale()
    }

    /// Why the device was lost, once it is. Nothing can be drawn on it any more.
    #[must_use]
    pub fn lost(&self) -> Option<String> {
        self.ctx.lost()
    }

    fn check(&self) -> Result<(), GpuError> {
        self.lost()
            .map_or(Ok(()), |reason| Err(GpuError::DeviceLost(reason)))
    }

    /// Replaces the world. The previous one stays in place when this fails.
    pub fn load(&mut self, world: &World) -> Result<(), GpuError> {
        self.check()?;
        validate(world).map_err(GpuError::InvalidInput)?;
        let grass = grass::meadows(&world.grass).map_err(GpuError::InvalidInput)?;
        let upload = || upload_world(&self.ctx, &self.layouts, world, grass);
        self.loaded = guarded(&self.ctx, upload)?;
        self.kept.iter_mut().for_each(Kept::forget);
        self.lamp_shadows.forget();
        self.find_anew();
        self.stats.loads += 1;
        Ok(())
    }

    /// The next frame keeps nothing of the light on what the last one showed.
    fn find_anew(&mut self) {
        if let Some(nearby) = self.targets.as_mut().and_then(|t| t.nearby.as_mut()) {
            nearby.forget();
        }
    }

    /// Uploads a model. Place it with [`Frame::models`].
    ///
    /// All of it happens before this returns. See [`Self::loader`] for a way that takes next to no
    /// time here.
    pub fn add_model(&mut self, model: &Model) -> Result<ModelId, GpuError> {
        let shelved = self.shelve(model)?;
        Ok(self.models.add(shelved))
    }

    /// Puts another model in the place of one. Its id stays the same. After an error the old one is
    /// still there.
    pub fn replace_model(&mut self, id: ModelId, model: &Model) -> Result<(), GpuError> {
        self.check()?;
        if !self.models.holds(id) {
            return Err(GpuError::InvalidInput(format!("{id:?} has been removed")));
        }
        let shelved = self.shelve(model)?;
        self.kept.iter_mut().for_each(Kept::forget);
        self.lamp_shadows.forget();
        self.models.replace(id, shelved);
        Ok(())
    }

    fn shelve(&mut self, model: &Model) -> Result<Shelved, GpuError> {
        self.check()?;
        let mut loaded = self.models.loader().load_now(model)?;
        let missing = || GpuError::InvalidInput("a model without an end".into());
        loaded.finished().ok_or_else(missing)
    }

    /// Compresses the pictures of models, materials, ground, particles, decals and skies that come
    /// from now on, and keeps them in this store. They take a quarter of the memory, and what is
    /// lost is hard to see. `None` leaves them as they are, which is so at first.
    ///
    /// Those that the store has are used at once. All others are shown as they are and compressed
    /// in the background once loading is over. Models then change to the compressed ones, a few
    /// megabytes in each frame, and everything else has them at the next start. Decals are the
    /// exception: they have to be alike, and are small enough to be compressed right away.
    ///
    /// The store also has the light of skies ([`Self::set_panorama_file`]) and the sizes of decal
    /// pictures, which any card can take as they are.
    ///
    /// Pictures stay as they are if their sides are not multiples of 4, if they are small, if they
    /// are to be seen pixel by pixel, and on cards that cannot read compressed ones.
    pub fn compress_pictures(&mut self, store: Option<Arc<Store>>) {
        self.models.loader.keep_in(store);
    }

    /// Has models that come from now on keep only those sizes of their pictures on the graphics card
    /// that can be seen from where the eye is. The others follow from the disk within some frames
    /// when it comes closer, and go again when they take room that is needed elsewhere. All of them
    /// together take no more than [`Quality::picture_room`]: if that is not enough, all pictures get
    /// coarser. Otherwise, as at first, all sizes are there from the start.
    ///
    /// This is for compressed pictures, see [`Self::compress_pictures`]. Others stay whole, as do
    /// those of ground, decals, particles and materials made of nodes. Pictures that stand alone
    /// have all sizes too, see [`Self::set_stills`].
    pub fn fit_pictures(&mut self, fits: bool) {
        self.fits = fits;
        self.set_quality(self.quality);
    }

    /// Whether pictures were compressed or have come in other sizes that models do not show yet, or
    /// whether such ones may be asked for. They are there after a few more
    /// images, so somebody who only draws when something has changed draws again.
    #[must_use]
    pub fn has_better_pictures(&self) -> bool {
        self.models.has_better_pictures()
    }

    /// Whether the next image brings such pictures closer. If not, other threads still work on
    /// them, and an image before they are done looks the same.
    #[must_use]
    pub fn brings_better_pictures(&self) -> bool {
        self.models.brings_better_pictures()
    }

    /// Whether other sizes of pictures may be asked for after a few more images.
    #[must_use]
    pub const fn asks_for_sizes(&self) -> bool {
        self.models.asks_for_sizes()
    }

    /// The bytes on the graphics card that [`Self::fit_pictures`] has a say in.
    #[must_use]
    pub fn fitted_bytes(&self) -> u64 {
        self.models.loader.fitted_bytes()
    }

    /// Whether some pictures are still being compressed in the background.
    #[must_use]
    pub fn is_compressing(&self) -> bool {
        self.models.loader.is_compressing()
    }

    /// Makes models ready on other threads, for [`Self::take_model`].
    #[must_use]
    pub fn loader(&self) -> ModelLoader {
        self.models.loader().clone()
    }

    /// Lets the graphics card copy more of a model that [`ModelLoader::load`] has prepared, and
    /// returns its id once all of it is there. Call it on every frame until then.
    ///
    /// `budget` is how many bytes the card may still copy in this frame. It goes down by what this
    /// uses, the last piece may be larger than what is left, and at zero nothing happens. A few
    /// megabytes take well below a millisecond on any card.
    pub fn take_model(
        &mut self,
        model: &mut LoadedModel,
        budget: &mut u64,
    ) -> Result<Option<ModelId>, GpuError> {
        self.check()?;
        if !model.is_for(&self.ctx) {
            let message = "a model was prepared for another graphics card";
            return Err(GpuError::InvalidInput(message.into()));
        }
        guarded(&self.ctx, || model.send(budget))?;
        Ok(model.finished().map(|shelved| self.models.add(shelved)))
    }

    /// Frees a model. Its id is never used again, and removing it twice does nothing.
    pub fn remove_model(&mut self, id: ModelId) {
        self.models.remove(id);
    }

    /// How many textures all models have between them. Those with the same picture share one.
    #[must_use]
    pub fn model_textures(&self) -> usize {
        self.models.textures()
    }

    /// Takes a material made of nodes, for things to wear as their [`super::Dress`]. Its shaders are
    /// compiled on another thread, and whatever wears it looks as before until they are there.
    /// `pictures` are for those that it lists, in that order. Missing ones are white, or flat.
    pub fn add_graph(
        &mut self,
        compiled: Arc<Compiled>,
        pictures: &[Option<GraphPicture>],
    ) -> GraphId {
        let models = &mut self.models;
        models.graphs.add(&models.loader, compiled, pictures)
    }

    /// Puts another one in its place, such as after somebody has moved a node. What was there before
    /// stays until this one can be drawn.
    pub fn replace_graph(
        &mut self,
        id: GraphId,
        compiled: Arc<Compiled>,
        pictures: &[Option<GraphPicture>],
    ) {
        let models = &mut self.models;
        (models.graphs).replace(&models.loader, id, compiled, pictures);
    }

    /// Frees a material. Its id is never used again.
    pub fn remove_graph(&mut self, id: GraphId) {
        let models = &mut self.models;
        models.graphs.remove(&models.loader, id);
    }

    /// How far a material has come, or nothing if there is none.
    pub fn graph_state(&self, id: GraphId) -> Option<GraphState> {
        self.models.graphs.state(id)
    }

    /// Uploads a picture for particles. Its colour is sRGB, and should go on under parts that are
    /// see-through, or these show as an edge.
    pub fn add_picture(&mut self, picture: &PictureFile) -> Result<PictureId, GpuError> {
        self.check()?;
        let limit = self.ctx.limits.max_texture_dimension_2d;
        picture.check(limit).map_err(GpuError::InvalidInput)?;
        let loader = self.models.loader();
        guarded(&self.ctx, || self.particles.add(loader, picture))?.map_err(GpuError::InvalidInput)
    }

    /// Frees a picture. Its id is never used again, and removing it twice does nothing.
    pub fn remove_picture(&mut self, id: PictureId) {
        self.particles.remove(id);
    }

    /// Uploads a picture for decals and tracks. It takes memory for 512 by 512 texels, up to three
    /// times: for its colour, its light, and its relief together with how rough and metallic it is.
    /// The first two are compressed if [`Self::compress_pictures`] was called before the first decal.
    pub fn add_decal_picture(
        &mut self,
        picture: &DecalPicture,
    ) -> Result<DecalPictureId, GpuError> {
        self.check()?;
        let ctx = self.ctx.clone();
        let loader = self.models.loader();
        let id = guarded(&ctx, || self.decals.add(loader, picture))?;
        // The textures may be others now.
        self.targets = None;
        id.map_err(GpuError::InvalidInput)
    }

    /// Frees a picture. Decals that still show it are left out. Its id is never used again, and
    /// removing it twice does nothing.
    pub fn remove_decal_picture(&mut self, id: DecalPictureId) {
        self.decals.remove(id);
    }

    /// Uploads a ground. Show it with [`Frame::grounds`].
    pub fn add_ground(&mut self, ground: &Ground) -> Result<GroundId, GpuError> {
        self.check()?;
        let limit = self.ctx.limits.max_texture_dimension_2d;
        ground.check(limit).map_err(GpuError::InvalidInput)?;
        let (ctx, layouts) = (self.ctx.clone(), &self.layouts);
        let loader = self.models.loader();
        guarded(&ctx, || self.grounds.add(&ctx, layouts, loader, ground))?
            .map_err(GpuError::InvalidInput)
    }

    /// Puts another ground in the place of one. Its id stays the same.
    pub fn replace_ground(&mut self, id: GroundId, ground: &Ground) -> Result<(), GpuError> {
        self.check()?;
        let limit = self.ctx.limits.max_texture_dimension_2d;
        let fits = self.grounds.check(id).and_then(|()| ground.check(limit));
        fits.map_err(GpuError::InvalidInput)?;
        let (ctx, layouts) = (self.ctx.clone(), &self.layouts);
        let loader = self.models.loader();
        guarded(&ctx, || {
            self.grounds.replace(&ctx, layouts, loader, id, ground)
        })?
        .map_err(GpuError::InvalidInput)
    }

    /// Makes room for ground of many kilometres, of which the graphics card gets the tiles near the
    /// eye. Show it with [`Frame::grounds`] like any other. It is not drawn before every tile of
    /// its coarsest level is there, and whatever is still missing after that looks coarser.
    ///
    /// On every frame, call [`Self::wanted_tiles`], prepare what is missing with a
    /// [`TileLoader`] on another thread, and give it to [`Self::take_tile`].
    pub fn add_wide_ground(&mut self, ground: &WideGround) -> Result<GroundId, GpuError> {
        self.check()?;
        let limit = self.ctx.limits.max_texture_dimension_2d;
        ground.check(limit).map_err(GpuError::InvalidInput)?;
        let (ctx, layouts) = (self.ctx.clone(), &self.layouts);
        let loader = self.models.loader();
        guarded(&ctx, || {
            self.grounds.add_wide(&ctx, layouts, loader, ground)
        })?
        .map_err(GpuError::InvalidInput)
    }

    /// Prepares tiles of a wide ground on any thread, for as long as it is not removed.
    pub fn tile_loader(&self, id: GroundId) -> Result<TileLoader, GpuError> {
        let loader = self.grounds.loader(&self.ctx, id);
        loader.map_err(GpuError::InvalidInput)
    }

    /// The tiles of a wide ground that the graphics card lacks for an eye at X and Z, those that
    /// have to come first at the front.
    pub fn wanted_tiles(&mut self, id: GroundId, eye: [f32; 2]) -> Result<Vec<WideTile>, GpuError> {
        let tiles = self.grounds.wanted(id, eye);
        tiles.map_err(GpuError::InvalidInput)
    }

    /// Whether the graphics card has a tile of a wide ground.
    #[must_use]
    pub fn has_tile(&self, id: GroundId, tile: WideTile) -> bool {
        self.grounds.has(id, tile)
    }

    /// Whether there is enough of a ground to draw it.
    #[must_use]
    pub fn is_ground_ready(&self, id: GroundId) -> bool {
        self.grounds.is_whole(id)
    }

    /// Puts a tile on the graphics card, also in the place of an older state of the same one.
    /// `budget` goes down by the bytes the card has to copy. Returns whether the tile had a place:
    /// not if the eye has moved on, or if the coarser tile that covers it is not there yet.
    pub fn take_tile(&mut self, tile: LoadedTile, budget: &mut u64) -> Result<bool, GpuError> {
        self.check()?;
        let bytes = tile.bytes;
        let ctx = self.ctx.clone();
        let taken = guarded(&ctx, || self.grounds.take(&ctx, tile))?;
        let taken = taken.map_err(GpuError::InvalidInput)?;
        if taken {
            *budget = budget.saturating_sub(bytes);
        }
        Ok(taken)
    }

    /// Frees a ground. Its id is never used again, and removing it twice does nothing.
    pub fn remove_ground(&mut self, id: GroundId) {
        self.grounds.remove(id);
    }

    /// Changes the heights of a rectangle of points, given row by row. Meant to be called on every
    /// frame while a brush is drawn over the ground: it takes time for the points that change and
    /// not for the size of the ground.
    pub fn set_heights(
        &mut self,
        id: GroundId,
        region: Region,
        heights: &[f32],
    ) -> Result<(), GpuError> {
        self.check()?;
        let ctx = self.ctx.clone();
        let done = guarded(&ctx, || self.grounds.set_heights(&ctx, id, region, heights))?;
        done.map_err(GpuError::InvalidInput)
    }

    /// Changes the shares of the layers in a rectangle of points of [`super::GroundMix`], one byte
    /// for every layer at each point.
    pub fn set_ground_mix(
        &mut self,
        id: GroundId,
        region: Region,
        shares: &[u8],
    ) -> Result<(), GpuError> {
        self.check()?;
        let ctx = self.ctx.clone();
        let done = guarded(&ctx, || self.grounds.set_mix(&ctx, id, region, shares))?;
        done.map_err(GpuError::InvalidInput)
    }

    /// Prepares the picture that [`super::Sky::panorama`] surrounds the scene with. `None` frees
    /// it.
    pub fn set_panorama(&mut self, panorama: Option<&Panorama>) -> Result<(), GpuError> {
        self.check()?;
        if let Some(panorama) = panorama {
            let limit = self.ctx.limits.max_texture_dimension_2d;
            panorama.check(limit).map_err(GpuError::InvalidInput)?;
        }
        self.panorama = match panorama {
            Some(p) => {
                let loader = self.models.loader();
                Some(guarded(&self.ctx, || self.blurrer.unroll(loader, p))?)
            }
            None => None,
        };
        // They hold on to the old one.
        self.targets = None;
        Ok(())
    }

    /// The same as [`Self::set_panorama`] with the picture as its file, see
    /// [`Panorama::from_file`]. What an earlier start has made of it is taken from the disk, and
    /// then the file is not even unpacked, see [`Self::compress_pictures`].
    pub fn set_panorama_file(&mut self, file: Option<&FileBytes>) -> Result<(), GpuError> {
        self.check()?;
        self.panorama = match file {
            Some(file) => {
                let loader = self.models.loader();
                let limit = self.ctx.limits.max_texture_dimension_2d;
                let made = guarded(&self.ctx, || self.blurrer.surround(loader, file, limit))?;
                Some(made.map_err(GpuError::InvalidInput)?)
            }
            None => None,
        };
        // They hold on to the old one.
        self.targets = None;
        Ok(())
    }

    /// Sets the table that [`Grade::lookup`] takes colours from. `None` frees it, and then colours stay.
    pub fn set_lookup(&mut self, lookup: Option<&Lookup>) -> Result<(), GpuError> {
        self.check()?;
        let plain = Lookup::plain();
        let table = lookup.unwrap_or(&plain);
        let made = guarded(&self.ctx, || table.upload(&self.ctx))?;
        self.lookup = (made, lookup.is_some());
        // They hold on to the old one.
        self.targets = None;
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
        if let Some(height) = frame.camera.parallel
            && !(height.is_finite() && height > 0.0)
        {
            return invalid(format!("a parallel view {height} m high"));
        }
        if frame
            .overlay
            .is_some_and(|o| o.len() != width as usize * height as usize * 4)
        {
            return invalid(format!("overlay does not cover {width}x{height} pixels"));
        }
        if frame.environment.sky.panorama.is_some() && self.panorama.is_none() {
            return invalid("the sky asks for a panorama and none is set".into());
        }
        for placed in frame.models {
            self.models.check(placed).map_err(GpuError::InvalidInput)?;
        }
        if let Some(grid) = &frame.grid {
            let square = dot(grid.across, grid.along).abs() < 1e-3;
            let one = |v| (dot(v, v) - 1.0).abs() < 1e-3;
            if !(square && one(grid.across) && one(grid.along) && grid.cell > 0.0) {
                return invalid(format!("a grid that is not square: {grid:?}"));
            }
        }
        for outline in frame.outlines {
            let missing = |list: &[usize], count| list.iter().any(|i| *i >= count);
            if missing(outline.models, frame.models.len())
                || missing(outline.instances, frame.instances.len())
            {
                return invalid("an outline around something that is not in the frame".into());
            }
        }
        let looks = frame.particles.iter().map(|b| &b.look);
        for look in looks.chain(frame.ribbons.iter().map(|b| &b.look)) {
            self.particles.check(look).map_err(GpuError::InvalidInput)?;
        }
        Waters::check(frame.waters)?;
        for id in frame.grounds {
            self.grounds.check(*id).map_err(GpuError::InvalidInput)?;
        }
        for stand in frame.stands {
            plants::check(stand, &self.models).map_err(GpuError::InvalidInput)?;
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
        profiler::zone!("scene");
        let choose = profiler::open!("what to draw");
        // What shines on the ground is the sun, and when that has set the moon, with what of its light gets through.
        let asked = frame.environment;
        let mut through = *frame;
        let suns = Suns::of(&asked);
        if let (Some(air), None) = (asked.sky.air, asked.sky.panorama) {
            through.environment.sun = suns.shining(&air, air.height * 1e-3).0;
            let up = |sun: Sun| sun.direction[1];
            let shining = (up(suns.first()), asked.sun.size, suns.second().map(up));
            self.atmosphere.prepare(&self.ctx, air, shining);
        }
        let above = suns.first().color;
        let frame = &through;
        let weather = weather(frame, &suns).filter(|_| self.quality.clouds > 0);
        let all_clouds = if let Some(weather) = weather {
            let source = || source(Sampling::Four, "clouds");
            if self.clouds.fit(&self.ctx, source, self.quality.clouds) {
                // They hold on to the old ones.
                self.targets = None;
            }
            self.clouds
                .turn(weather, frame.time, frame.camera.eye, self.stills)
        } else {
            self.clouds.rest();
            false
        };
        // A wire frame and a parallel view gain nothing from the ones before, and what adds up has no
        // room for how much shows of a backdrop.
        let alone = frame.display == Display::Wire
            || frame.camera.parallel.is_some()
            || frame.backdrop == Backdrop::Clear;
        let sampling = sampling_of(self.quality, self.stills || alone);
        let sampling = self.ready_for(sampling, self.stills || alone);
        let adds = sampling == Sampling::One;
        if let Some((times, groups)) = self.timer.as_mut().and_then(Timer::fresh) {
            let at_full = [Part::Resolve, Part::Bloom, Part::Present];
            let steady = at_full.map(|part| times.part_ms[part as usize]);
            let steady = if adds { steady.iter().sum() } else { 0.0 };
            self.governor.observe(times, steady);
            self.rays.observe(times, groups, &self.governor);
        }
        let now = std::time::Instant::now();
        let gap = (self.begun.replace(now))
            .map_or(f64::INFINITY, |then| (now - then).as_secs_f64() * 1000.0);
        self.rays.begin(gap, &self.governor);
        self.set_sampling(sampling);
        self.frames += 1;
        let full = std::mem::take(&mut self.rest).full;
        if full {
            self.governor.restart();
        }
        let scale = if full { 1.0 } else { self.governor.scale() };
        self.rest.rough = scale < 1.0 && self.governor.has_budget();
        let share = f64::from(scale);
        let inner = [size.0, size.1].map(|v| ((f64::from(v) * share).round() as u32).max(1));
        let inner = (inner[0], inner[1]);
        let surrounded = frame.environment.sky.panorama.is_some();
        let bounces = frame.environment.bounce > 0.0
            && self.quality.bounce > 0
            && frame.display == Display::Lit
            && frame.camera.parallel.is_none();
        let mirrored = frame.environment.mirrors > 0.0
            && self.quality.mirrors > 0
            && frame.display == Display::Lit
            && frame.camera.parallel.is_none();
        let changed = if bounces {
            let outlooks = mirrored && self.quality.outlooks > 0;
            let units = self.quality.ray_units;
            self.bounce.begin(
                &self.ctx,
                &self.layouts.frame,
                [outlooks, units, adds, self.waits],
            )
        } else {
            self.bounce.end(&self.ctx.device)
        };
        if changed {
            // They hold on to the old one.
            self.targets = None;
        }
        let mist = (frame.environment.mist)
            .filter(|mist| mist.density > 0.0)
            .filter(|_| frame.display == Display::Lit && frame.camera.parallel.is_none());
        let columns = if mist.is_some() {
            self.mist.begin(&self.ctx, &self.layouts.frame, self.waits);
            self.quality.mist
        } else {
            0
        };
        let wanted = Shown {
            size,
            inner,
            sampling,
            surrounded,
            mirrored,
            glances: bounces && mirrored && self.quality.outlooks > 0 && self.quality.glances,
            columns,
            clouded: weather.is_some() && frame.camera.parallel.is_none(),
        };
        if self.targets.as_ref().is_none_or(|t| t.shown != wanted) {
            // Free the previous set first. Two at once would double the peak.
            self.targets = None;
            if !adds {
                self.temporal = None;
            } else if self.temporal.as_ref().is_none_or(|t| t.size != size) {
                self.temporal = None;
                self.temporal = Some(Temporal::new(&self.ctx.device, size, self.light));
            }
            self.targets = Some(self.create_targets(wanted));
        }
        let ctx = self.ctx.clone();
        let queue = &ctx.queue;
        let part = profiler::open!("models: where");
        let view = View::new(&frame.camera, size.0 as f32 / size.1 as f32);
        let sight = Sight::new(&view, size.1 as f32, self.quality.models);
        // Pictures that add up are read finer than one that stands alone.
        let finer = if adds { FINER.exp2() } else { 1.0 };
        let gaze = Gaze::new(&view, size.1 as f32 * finer);
        let sizes = profiler::open!("sizes of pictures");
        self.models.look_at(frame.models, frame.stands, &gaze);
        sizes.end();
        let (placed, solids) = self.models.gather(&ctx, frame.models, &sight, self.waits);
        let shapes = plants::Shapes::new(self.shapes.take(), &mut self.models, &ctx, frame.stands);
        part.end();
        let part = profiler::open!("water");
        let wet = frame.display != Display::Wire && self.waters.prepare(&ctx, frame.waters, &view);
        if (wet || placed.iter().any(|d| d.through))
            && let Some(targets) = &self.targets
            && targets.behind.is_none()
        {
            let made = self.create_behind(targets);
            if let Some(targets) = &mut self.targets {
                (targets.behind, targets.frame) = made;
            }
        }
        part.end();
        let Some(targets) = &mut self.targets else {
            return;
        };
        if !frame.outlines.is_empty() && targets.mask.is_none() {
            targets.mask = Some(Mask::new(&ctx.device, inner));
        }
        let loaded = &self.loaded;
        targets.overlay.update(queue, frame.overlay);

        // ---- What to draw ----
        let since = self.temporal.as_ref().and_then(|t| t.since(frame.time));
        let step = (self.temporal.as_mut()).map(|t| t.begin(&view, frame.time, inner, frame.cut));
        // So far away the wind moves things by less than a tenth of a pixel from one picture to the
        // next. Tips of trees and grass get about a fifth of a metre per second out of each metre.
        let sways = since.map_or(0.0, |since| {
            let [x, z] = frame.environment.wind;
            let pixels = 0.5 * size.1 as f32 / view.tan[1];
            0.2 * x.hypot(z) * since.clamp(0.0, 0.1) * pixels / 0.1
        });
        let Some(p) = self.pipelines.get() else {
            return;
        };
        let mut moving: Vec<Item> = frame
            .instances
            .iter()
            .flat_map(|i| loaded.items(i))
            .collect();
        let mut soup_vertices: Vec<PackedVertex> = Vec::new();
        for soup in frame.soups.iter().filter(|s| !s.vertices.is_empty()) {
            let points = soup.vertices.iter().map(|v| v.position);
            let (center, radius) = sphere(points.clone());
            moving.push(Item {
                shape: Shape::Soup {
                    first: soup_vertices.len() as u32,
                    count: soup.vertices.len() as u32,
                },
                packed: pack_instance(&Instance::at(0, soup.material, [0.0; 3])),
                center,
                radius,
                half: half_box(points, center),
                glass: loaded.glass[soup.material as usize],
            });
            soup_vertices.extend(soup.vertices.iter().map(pack_vertex));
        }

        let part = profiler::open!("ground");
        let lit = frame.display == Display::Lit;
        // Without light of the sun there is nothing that maps could take away. What they still show stays
        // true, and is there when it comes back.
        let sunlit = lit && frame.environment.sun.color.iter().any(|c| *c > 0.0);
        let wire = frame.display == Display::Wire && p.wire.is_some();
        let sun = unit(frame.environment.sun.direction, [0.0, 1.0, 0.0]);
        self.grounds.renew(&ctx.device, &self.layouts);
        let spreads = self.grounds.gather(queue, frame.grounds, &view);
        let shadow_distance = frame.environment.sun.shadow_distance;
        let land = || self.grounds.corners(&spreads, view.eye, shadow_distance);
        part.end();
        let part = profiler::open!("maps of the sun: where");
        let casts = |item: &&Item| !item.glass;
        let sphere = |item: &Item| (item.center, item.radius);
        let ball = |d: &Drawn| (d.center, d.radius);
        let steady = solids.iter().filter(|d| d.still);
        let still = loaded.items.iter().filter(casts).map(sphere);
        let growing = plants::shading(frame.stands, view.eye, shadow_distance);
        let still = still.chain(steady.map(ball)).chain(growing.clone());
        let moved = moving.iter().filter(casts).map(sphere);
        let moved = moved.chain(solids.iter().map(ball));
        // Shadows finer than the picture would cost time and not be seen.
        let wanted = self.quality.sun_shadows as f32 * scale;
        let map_size = (wanted / 64.0).ceil() as u32 * 64;
        let map_size = map_size.clamp(256, MAP_SIZE);
        let maps = if view.parallel {
            let world = loaded.items.iter().chain(&moving);
            let world = world.filter(casts).map(|i| (i.center, i.radius, i.half));
            let models = solids.iter().map(|d| (d.center, d.radius, d.half));
            let pieces = spreads.iter().flat_map(|s| &s.pieces);
            let ground = pieces.map(|p| (p.center, p.radius, p.half));
            let plants = growing.map(|(center, radius)| (center, radius, [radius; 3]));
            let all: Vec<_> = world.chain(models).chain(ground).chain(plants).collect();
            one_cascade(&view, sun, &all, map_size)
        } else {
            let suns = self
                .followed
                .follow(sun, frame.environment.sun.size, frame.cut || !sunlit);
            let deep = |sun: Vec3| {
                let still = depth_range(still.clone().chain(land()), sun);
                let moved = depth_range(moved.clone(), sun);
                (still, [still[0].min(moved[0]), still[1].max(moved[1])])
            };
            let mut deeps = [deep(suns[0]); CASCADES];
            for i in 1..CASCADES {
                deeps[i] = if suns[i] == suns[i - 1] {
                    deeps[i - 1]
                } else {
                    deep(suns[i])
                };
            }
            let far = CASCADES - 1;
            let suns = std::array::from_fn(|i| {
                let (still, all) = deeps[i];
                (suns[i], if i == far { still } else { all })
            });
            cascades(&view, suns, shadow_distance, map_size)
        };

        let still_grounds = self.grounds.revisions(frame.grounds);
        let mut fresh: [Fresh; CASCADES] = Default::default();
        // The first maps can show what moves, and the last one has nothing else.
        let far = CASCADES - 1;
        // What is kept of the nearest map has to be put together with the rest in each frame that
        // shows plants, or in which the eye moves. That has to be worth it.
        let near = solids.iter().filter(|d| d.still);
        let near = near.filter(|d| maps[0].holds(d.center, d.radius));
        let near = near.map(Drawn::triangles).sum::<u64>();
        let keeps = [!view.parallel && near >= KEPT_NEAR, true, true];
        if sunlit {
            let mut still = Still {
                models: named(frame.models, &solids),
                grounds: still_grounds.clone(),
                plants: Vec::new(),
            };
            if frame.cut {
                // What is kept is rounded each time that it moves along with the eye.
                self.kept.iter_mut().for_each(Kept::forget);
            }
            for map in 0..CASCADES {
                if !keeps[map] {
                    self.kept[map].forget();
                    continue;
                }
                let (names, places) = if map == 0 {
                    // They sway before one's eyes.
                    Default::default()
                } else {
                    plants::names(frame.stands, &maps[map], map == far)
                };
                still.plants = names;
                let turns = match map {
                    0 => Again::Near(frame.camera.eye),
                    _ if map == far => Again::Nothing,
                    _ => Again::Plants,
                };
                fresh[map] = self.kept[map].plan(
                    (maps[map], map_size),
                    &still,
                    || around(frame.models, &solids),
                    places,
                    (frame.time, turns),
                );
            }
        }
        part.end();
        let part = profiler::open!("models: parts");
        let mut views = vec![Sought {
            planes: view.planes(),
            still: None,
        }];
        // What moves in the first maps, and the parts of those with still things.
        if sunlit {
            views.extend((0..far).map(|map| Sought {
                planes: maps[map].planes(),
                still: keeps[map].then_some(false),
            }));
            for (map, fresh) in maps[..far].iter().zip(&fresh) {
                views.extend(fresh.places.iter().map(|place| Sought {
                    planes: map.part(*place, map_size).planes(),
                    still: Some(true),
                }));
            }
        }
        let seen = solids.iter().filter(|d| view.sees(d.center, d.radius));
        let hides = self.quality.hiding
            && !wire
            && seen.map(Drawn::triangles).sum::<u64>() >= hiding::WORTH
            && self.hiding.pays(self.models.hidden());
        let known = if hides {
            &targets.far.buffer
        } else {
            &self.hiding.nothing
        };
        self.models
            .plan(&ctx, &sight, &placed, &views, (known, hides));

        part.end();
        let part = profiler::open!("bounced light and plants");
        if bounces {
            self.grounds.trace(frame.grounds);
        }
        if !wire {
            self.grass
                .press(&ctx, frame.camera.eye, frame.time, frame.presses);
        }
        // Those of the eye and of each part of a map that is drawn again, side by side.
        enum Crops {
            Eye(plants::Crop<plants::Planted>),
            Map(plants::Crop<Vec<ModelBatch>>),
        }
        let mut looks = vec![None];
        for (map, fresh) in fresh.iter().enumerate().skip(1) {
            looks.extend(fresh.places.iter().map(|place| Some((map, *place))));
        }
        let plenty = self.quality.plants;
        let trodden = &self.grass.trodden;
        let plants = || {
            profiler::zone!("plants");
            threads::Pool::shared().map(looks, |place| {
                let Some((map, place)) = place else {
                    let shades = sunlit.then_some(&maps[0]);
                    let fine = size.1 as f32 * plenty as f32 * 0.01;
                    let (seen, sizes) = ((&view, &sight), (fine, sways));
                    return Crops::Eye(shapes.seen(frame.stands, seen, sizes, shades, trodden));
                };
                let part = maps[map].part(place, map_size);
                Crops::Map(if map == far {
                    let within = (&part, maps[map].reaches());
                    shapes.far(frame.stands, &sight, within)
                } else {
                    shapes.middle(frame.stands, (&view, &sight), &part)
                })
            })
        };
        // These take a while, and none needs what the others find.
        let bounced = || {
            profiler::zone!("bounced light");
            let mut glowing = glows::Chosen::default();
            let rule = if bounces {
                let ground = self.grounds.traced(frame.grounds);
                let ground = ground.map(|shape| bounce::Placed {
                    shape,
                    transform: [
                        [1.0, 0.0, 0.0, 0.0],
                        [0.0, 1.0, 0.0, 0.0],
                        [0.0, 0.0, 1.0, 0.0],
                    ],
                    lamps: None,
                    tint: [1.0; 3],
                    glow: [0.0; 3],
                    has_lamps: false,
                });
                let world = loaded.placed.iter().chain(frame.instances).filter_map(|i| {
                    let [tint, glow] = (*loaded.tones.get(i.material as usize)?)?;
                    Some(bounce::Placed {
                        shape: loaded.traced[i.mesh as usize].as_ref()?,
                        transform: i.transform,
                        lamps: None,
                        tint,
                        glow,
                        has_lamps: false,
                    })
                });
                let models = self.models.met(frame.models);
                let models = models.iter().map(|p| bounce::Placed {
                    shape: &p.shape,
                    transform: p.transform,
                    lamps: p.lamps,
                    tint: p.tint,
                    glow: p.glow,
                    has_lamps: false,
                });
                let (plants, crowns): (Vec<_>, Vec<_>) =
                    plants::traced(frame.stands, &self.models, view.eye).unzip();
                let boxes = loaded.items.iter().chain(&moving);
                let boxes = boxes.map(|i| (i.center, i.half)).chain(crowns);
                let boxes = boxes.chain(placed.iter().map(|d| (d.center, d.half)));
                let pieces = spreads.iter().flat_map(|s| &s.pieces);
                let boxes = boxes.chain(pieces.map(|p| (p.center, p.half)));
                let mut things: Vec<_> = ground.chain(world).chain(models).chain(plants).collect();
                let all = glows::gather(&mut things, frame.lights);
                // A picture holds the names of those that can lead, and has room for 255.
                let sharp = self.quality.sharp_glows.min(255);
                let most = [self.quality.glows, sharp].map(|n| n as usize);
                glowing = glows::chosen(&all, &view, most);
                let outlooks = if mirrored { self.quality.outlooks } else { 0 };
                let part = self.rays.part(self.quality.bounce + outlooks);
                let some = |all: u32| (f64::from(all) * part).ceil() as u32;
                let setting = bounce::Setting {
                    eye: view.eye,
                    seen: &|center, radius| view.sees(center, radius),
                    environment: &frame.environment,
                    sky: (self.panorama.as_ref())
                        .filter(|_| frame.environment.sky.panorama.is_some())
                        .map(|panorama| &panorama.parts),
                    lights: frame.lights,
                    glows: &all,
                    things,
                    boxes: boxes.collect(),
                    turns: some(self.quality.bounce) as usize,
                    outlooks: some(outlooks),
                };
                self.bounce.prepare(&ctx, setting, self.waits)
            } else {
                bounce::Rule::default()
            };
            (rule, glowing)
        };
        let cover = || {
            if wire {
                return;
            }
            profiler::zone!("cover");
            let [x, _, z] = frame.camera.eye;
            let meadows = loaded.grass.iter().chain(frame.meadows.iter().copied());
            self.cover.show(&ctx, [x, z], plenty, meadows);
        };
        let pool = threads::Pool::shared();
        let ((rule, glowing), (crops, ())) = pool.join(bounced, || pool.join(plants, cover));

        part.end();
        let part = profiler::open!("lamps");
        let mut nearest: Vec<_> = (frame.lights.iter())
            .filter(|l| lit && l.range > 0.0 && l.color.iter().any(|c| *c > 0.0))
            .filter(|l| {
                let (center, radius) = lamps::reach(l);
                view.sees(center, radius)
            })
            .collect();
        nearest.sort_by(|a, b| {
            let gap = |l: &PointLight| {
                let mut d = sub(l.position, view.eye);
                if view.parallel {
                    let deep = dot(d, view.forward);
                    d = std::array::from_fn(|k| d[k] - view.forward[k] * deep);
                }
                dot(d, d).sqrt() - l.range
            };
            gap(a).total_cmp(&gap(b))
        });
        nearest.truncate(MAX_LIGHTS);
        let placed_lamps = nearest.len();
        nearest.extend(glowing.sharp.iter().map(|(lamp, _)| lamp));
        nearest.extend(&glowing.rest);
        nearest.truncate(MAX_LIGHTS);
        // The first of those whose light is found for one pixel in four.
        let first_glowing = (placed_lamps + glowing.sharp.len()).min(nearest.len());
        let pixel = 2.0 * view.tan[1] / inner.1 as f32;
        let largest = self.quality.lamp_shadows.min(1024);
        let casting = nearest.iter().filter(|l| l.shadow && largest > 0);
        let mut casting: Vec<(&PointLight, f32)> = casting
            .map(|l| (*l, lamps::wanted_size(l, &view, pixel)))
            .collect();
        casting.sort_by(|(_, a), (_, b)| b.total_cmp(a));
        let shadowed = self.lamp_shadows.assign(&casting, largest);
        // For each light where its shadow maps start in the list of the shader, if it has any.
        let mut tiles: Vec<PackedTile> = Vec::new();
        let mut packed: Vec<PackedLight> = Vec::new();
        for (i, light) in nearest.iter().enumerate() {
            let own = casting
                .iter()
                .position(|(other, _)| std::ptr::eq(*other, *light));
            let own = own.and_then(|at| shadowed[at]);
            let shadow = own.map(|own| {
                let (first, maps) = (tiles.len(), self.lamp_shadows.maps(own));
                tiles.extend(maps.iter().map(lamps::Map::packed));
                (first, maps[0].view.texel)
            });
            let light = lamps::pack(light, shadow);
            packed.push(match i.checked_sub(placed_lamps) {
                None => light,
                Some(i) => match glowing.sharp.get(i) {
                    Some((_, channel)) => light.seen().through(*channel),
                    None => light.seen(),
                },
            });
        }
        let mut lacks = 0;
        if !packed[..placed_lamps].iter().any(PackedLight::special) {
            lacks |= without::SPECIAL_LAMPS;
        }
        if placed_lamps == 0 {
            lacks |= without::LAMPS;
        }
        if first_glowing == placed_lamps {
            lacks |= without::GLOWS;
        }
        if !self.quality.soft_shadows {
            lacks |= without::SOFT_EDGES;
        }
        part.end();
        let part = profiler::open!("decals");
        let listed = if wire {
            [0.0; 4]
        } else {
            let into = [&self.lights[1], &self.decal_rows];
            let lists = (frame.decals, frame.tracks);
            self.decals.list(queue, into, &view, lists)
        };
        let decals = listed[2] > 0.0;
        if !decals {
            lacks |= without::DECALS;
        }
        if !bounces {
            lacks |= without::BOUNCE;
        }
        if !mirrored {
            lacks |= without::MIRRORS;
        }
        part.end();
        let part = profiler::open!("shaders");
        let glances = targets.glances.is_some() && self.bounce.can_glance(self.waits);
        if !glances {
            lacks |= without::GLANCES;
        }
        let gpu = (&ctx.device, &self.layouts);
        let all = placed.iter().chain(&shapes.list);
        let mut meshes = loaded.items.iter().chain(&moving);
        let glass = (p.glass.job()).filter(|_| !wire && meshes.clone().any(|item| item.glass));
        let lines = p.wire.as_ref().filter(|_| wire).and_then(Rare::job);
        let meshes = (!wire && meshes.next().is_some()).then(|| p.mesh.jobs(lacks));
        let meshes = meshes.into_iter().flatten().chain(glass).chain(lines);
        let puffs = self.particles.job(&ctx.device, &self.layouts, sampling);
        let puffs = puffs.map(|job| (When::Later, job));
        let others = self.grounds.jobs(lacks, wire).chain(meshes).chain(puffs);
        let compiling = self.models.fit(gpu, lacks, all, others, self.waits)
            | self
                .waters
                .fit(gpu, self.light, (sampling, lacks), self.waits)
            || self.models.graphs.busy();
        part.end();
        let part = profiler::open!("lamps: cells");
        let reaches: Vec<_> = nearest.iter().map(|l| lamps::reach(l)).collect();
        let cells = Cells::new(&view, &reaches, first_glowing);
        let [all, bits, maps_of] = &self.lights;
        queue.write_buffer(all, 0, cast_slice(&packed));
        queue.write_buffer(bits, 0, cast_slice(&cells.bits));
        queue.write_buffer(maps_of, 0, cast_slice(&tiles));

        part.end();
        let part = profiler::open!("lamps: what their maps show");
        // What is in each of those maps, to see which have to be drawn again.
        let mut holders: Vec<(&PointLight, usize)> = Vec::new();
        for ((light, _), own) in casting.iter().zip(&shadowed) {
            if let Some(own) = *own
                && holders.iter().all(|(_, other)| *other != own)
            {
                holders.push((*light, own));
            }
        }
        let frames = self.frames;
        let called = |say: &dyn Fn(&mut Mixed)| {
            let mut hash = Mixed::default();
            say(&mut hash);
            hash.finish()
        };
        let (lamp_shadows, given) = (&self.lamp_shadows, &self.models);
        let in_maps = |(light, own): (&PointLight, usize)| {
            let near = |center: Vec3, radius: f32| {
                let gap = sub(center, light.position);
                dot(gap, gap) < (light.range + radius).powi(2)
            };
            let world: Vec<&Item> = (loaded.items.iter().chain(&moving))
                .filter(casts)
                .filter(|i| near(i.center, i.radius))
                .collect();
            let dark = |d: &&Drawn| near(d.center, d.radius) && !d.covers(light.position);
            let models = solids.iter().filter(dark).map(|d| (d, OnceCell::new()));
            let models: Vec<_> = models.collect();
            let shown = lamp_shadows.maps(own).iter().enumerate().map(|(m, map)| {
                let mut shading = Vec::new();
                let whole = |ball: (Vec3, f32), say: &dyn Fn(&mut Mixed)| {
                    let name = called(say);
                    let thing = name;
                    Shading { thing, name, ball }
                };
                let everywhere = ([0.0; 3], f32::INFINITY);
                for item in world.iter().filter(|i| map.view.holds(i.center, i.radius)) {
                    shading.push(whole(sphere(item), &|hash| item.sign(frames, hash)));
                }
                for (model, joints) in models
                    .iter()
                    .filter(|(d, _)| map.view.holds(d.center, d.radius))
                {
                    let all = whole(ball(model), &|mut hash| model.sign(frame.models, &mut hash));
                    let texels = map.view.texels(model.center, model.radius, map.place.size);
                    // Of what is large there often is only a part that moves.
                    let large = texels.is_some_and(|texels| texels.area() > LARGE_IN_A_MAP);
                    let joints = || joints.get_or_init(|| given.joints(model, frame.models));
                    if !large || joints().is_empty() {
                        shading.push(all);
                        continue;
                    }
                    let inside = joints().iter().filter(|(_, (c, r))| map.view.holds(*c, *r));
                    let thing = all.thing;
                    shading.extend(inside.map(|&(name, ball)| Shading { thing, name, ball }));
                }
                // All together, as they are drawn together.
                let plants = || plants::lamp_names(frame.stands, &map.view);
                if plants().next().is_some() {
                    let say = |hash: &mut Mixed| plants().for_each(|name| name.hash(hash));
                    shading.push(whole(everywhere, &say));
                }
                for spread in &spreads {
                    let mut pieces = spread.pieces.iter();
                    if pieces.any(|p| map.view.holds(p.center, p.radius)) {
                        shading.push(whole(everywhere, &|hash| still_grounds.hash(hash)));
                    }
                }
                ((own, m), shading)
            });
            shown.collect::<Vec<_>>()
        };
        let wanted: Vec<((usize, usize), Vec<Shading>)> =
            (threads::Pool::shared().map(holders, in_maps).into_iter())
                .flatten()
                .collect();
        let renewed = self
            .lamp_shadows
            .refresh(wanted, self.quality.lamp_updates as usize);

        part.end();
        let part = profiler::open!("plants: rows");
        // The memory of the last picture will do.
        let mut stream = std::mem::take(&mut self.spare.0);
        let mut rows = std::mem::take(&mut self.spare.1);
        stream.clear();
        rows.clear();
        let mut pieces = Vec::new();
        let mut planted = plants::Planted::default();
        let mut mapped = Vec::new();
        for crop in crops {
            match crop {
                Crops::Eye(crop) => planted = crop.gather(&mut rows),
                Crops::Map(crop) => mapped.push(crop),
            }
        }
        let mut mapped = mapped.into_iter();
        part.end();
        let part = profiler::open!("maps of the sun: draws");
        // All that is in a map, or of that only what stands still or does not.
        let mut casters = |models: &mut Models,
                           map: &Cascade,
                           still: Option<bool>,
                           list: Option<usize>,
                           plants: Vec<ModelBatch>,
                           rows: &mut Vec<Placement>| {
            let of = |all: bool, these| if all { these } else { &[][..] };
            let still_items = of(still != Some(false), &loaded.items);
            let items = still_items.iter().chain(of(still != Some(true), &moving));
            let inside = items
                .filter(casts)
                .filter(|i| map.holds(i.center, i.radius));
            let chosen = (0..).zip(&solids).filter(|(_, d)| {
                still.is_none_or(|still| d.still == still) && map.holds(d.center, d.radius)
            });
            let chosen = chosen.map(|(at, _)| at);
            let ground = |c, r| still != Some(false) && map.holds(c, r);
            Casters {
                world: batch(inside, &mut stream),
                models: models.batch(
                    gpu,
                    (Stage::Shadow, list),
                    &solids,
                    chosen,
                    Order::Toward(map.sun()),
                    rows,
                ),
                plants,
                ground: Grounds::batch(&spreads, ground, &mut pieces),
            }
        };
        let mut moved = Vec::new();
        if sunlit {
            let models = &mut self.models;
            let mut swaying = Some(planted.near);
            let mut parts = CASCADES..;
            for (map, fresh) in fresh.into_iter().enumerate() {
                let whole = &maps[map];
                let mut places = Vec::new();
                for place in fresh.places {
                    let part = whole.part(place, map_size);
                    let plants = if map == 0 { None } else { mapped.next() };
                    let plants = plants.map(|crop| crop.gather(&mut rows));
                    let plants = plants.unwrap_or_default();
                    // What is far away is never in a list.
                    let list = if map == far { None } else { parts.next() };
                    let all = casters(models, &part, Some(true), list, plants, &mut rows);
                    places.push((place, all));
                }
                let mut mixed = Vec::new();
                let mut movers = Casters::default();
                if map != far {
                    let plants = swaying.take().unwrap_or_default();
                    let everywhere = fresh.shift.is_some() || !plants.is_empty();
                    let still = keeps[map].then_some(false);
                    movers = casters(models, whole, still, Some(1 + map), plants, &mut rows);
                    let balls = moving.iter().filter(casts).map(sphere);
                    let balls = balls.chain(solids.iter().filter(|d| !d.still).map(ball));
                    let now = balls.filter_map(|(c, r)| whole.texels(c, r, map_size));
                    let now = gathered(&now.collect::<Vec<_>>(), map_size);
                    mixed.extend(places.iter().map(|(place, _)| *place));
                    mixed.extend(&now);
                    mixed.append(&mut self.crossed[map]);
                    mixed = if everywhere {
                        vec![Rect::all(map_size)]
                    } else {
                        // The map may have been larger in the last frame.
                        gathered(&mixed, map_size)
                    };
                    self.crossed[map] = if everywhere && map == 0 {
                        // Plants may be gone in the next one.
                        vec![Rect::all(map_size)]
                    } else {
                        now
                    };
                }
                moved.push(Moved {
                    keeps: keeps[map],
                    shift: fresh.shift,
                    fresh: places,
                    mixed,
                    movers,
                });
            }
        }
        part.end();
        let part = profiler::open!("lamps: draws");
        // With `among` only what is, or is not, in the copy of what stands still.
        let mut in_map = |models: &mut Models,
                          map: &lamps::Map,
                          parts: &[Rect],
                          among: Option<(&_, bool)>| {
            let (tile, size) = (&map.view, map.place.size);
            let inside = |center: Vec3, radius: f32| {
                let texels = || tile.texels(center, radius, size);
                let touches = |t: Rect| parts.iter().any(|part| t.within(*part).is_some());
                tile.holds(center, radius)
                    && (parts == [Rect::all(size)] || texels().is_some_and(touches))
            };
            let items = loaded.items.iter().chain(&moving).filter(casts);
            let wanted = |say: &dyn Fn(&mut Mixed)| {
                among.is_none_or(|(still, of): (&lamps::Still, bool)| still.has(called(say)) == of)
            };
            let items = items.filter(|i| inside(i.center, i.radius));
            let items = items.filter(|i| wanted(&|hash| i.sign(frames, hash)));
            let chosen = (0..).zip(&solids);
            let chosen = chosen.filter(|(_, d)| inside(d.center, d.radius) && !d.covers(tile.eye));
            let chosen =
                chosen.filter(|(_, d)| wanted(&|mut hash| d.sign(frame.models, &mut hash)));
            let names = || plants::lamp_names(frame.stands, tile);
            let plants = wanted(&|hash| names().for_each(|name| name.hash(hash)));
            let ground = wanted(&|hash| still_grounds.hash(hash));
            Casters {
                world: batch(items, &mut stream),
                models: models.batch(
                    gpu,
                    (Stage::Shadow, None),
                    &solids,
                    chosen.map(|(at, _)| at),
                    Order::From(tile.eye),
                    &mut rows,
                ),
                plants: if plants {
                    shapes.lamp(frame.stands, &sight, tile).gather(&mut rows)
                } else {
                    Vec::new()
                },
                ground: Grounds::batch(&spreads, |c, r| ground && tile.holds(c, r), &mut pieces),
            }
        };
        // For each what is new in the copy, and what goes into the map itself.
        let tile_draws: Vec<(Option<Casters>, Casters)> = (renewed.iter())
            .map(|to| {
                let map = &self.lamp_shadows.maps(to.light)[to.map];
                let still = to.still.as_ref();
                let fresh = still.filter(|still| still.is_new).map(|still| {
                    let all = [Rect::all(map.place.size)];
                    in_map(&mut self.models, map, &all, Some((still, true)))
                });
                let among = still.map(|still| (still, false));
                (fresh, in_map(&mut self.models, map, &to.parts, among))
            })
            .collect();
        if renewed.iter().any(|to| to.still.is_some()) {
            self.still_lamps
                .get_or_insert_with(|| StillLamps::new(&ctx, &self.layouts));
        }
        part.end();
        let part = profiler::open!("draws");
        let visible = |item: &&Item| view.sees(item.center, item.radius);
        let items = || loaded.items.iter().chain(&moving).filter(visible);
        let solid = batch(items().filter(casts), &mut stream);
        let ground = Grounds::batch(&spreads, |c, r| view.sees(c, r), &mut pieces);
        let near = Order::From(view.eye);
        let seen = |wanted: fn(&Drawn) -> bool| seen_by(&placed, &view, wanted);
        let upright = |d: &Drawn| !d.blended && !d.through;
        let lines = p.wire.as_ref().filter(|_| wire).and_then(Rare::get);
        // Without meshes there may be none.
        let (scene_stage, mesh_pipeline) = if wire {
            (Stage::Wire, lines.cloned())
        } else {
            (Stage::Scene, p.mesh.get(lacks))
        };
        let mesh_pipeline = mesh_pipeline.as_ref();
        let mut solid_models = self.models.batch(
            gpu,
            (scene_stage, Some(0)),
            &placed,
            seen(upright),
            // The pass for depth has gone before.
            Order::Alike,
            &mut rows,
        );
        let mut deep_models = {
            let seen = seen_by(&solids, &view, |_| true);
            self.models
                .batch(gpu, (Stage::Depth, Some(0)), &solids, seen, near, &mut rows)
        };
        self.hiding.begin();
        if hides {
            self.hiding.gate(&mut deep_models, &solids, true);
            self.hiding.gate(&mut solid_models, &placed, false);
        }
        let displaced = {
            let moved = seen_by(&solids, &view, Drawn::has_moved);
            self.models.movers(gpu, &solids, moved, &mut rows)
        };
        let swayers = self.models.swayers(gpu, &shapes.list, &planted.swaying);
        let clear_models = self.models.batch(
            gpu,
            (scene_stage, None),
            &placed,
            seen(|d| d.through),
            near,
            &mut rows,
        );
        let smooth_models = if glances {
            let smooth = seen(|d| d.smooth);
            let stage = (Stage::Glance, None);
            self.models
                .batch(gpu, stage, &placed, smooth, near, &mut rows)
        } else {
            Vec::new()
        };
        let sunny = moved.iter().flat_map(|m| {
            let kept = m.fresh.iter().map(|(_, all)| all);
            kept.chain([&m.movers])
        });
        let lamps = tile_draws
            .iter()
            .flat_map(|(fresh, own)| fresh.iter().chain([own]));
        for casters in sunny.chain(lamps) {
            let (list, shadows) = (&shapes.list, &casters.plants);
            self.models.need(gpu, Stage::Shadow, list, shadows);
        }
        self.models
            .need(gpu, scene_stage, &shapes.list, &planted.lit);
        self.models
            .need(gpu, Stage::Depth, &shapes.list, &planted.deep);
        part.end();
        let part = profiler::open!("grass");
        let grass = if wire {
            Vec::new()
        } else {
            let meadows = loaded.grass.iter().chain(frame.meadows.iter().copied());
            self.grass.gather(&ctx, &view, self.quality.plants, meadows)
        };
        part.end();
        let part = profiler::open!("particles and glass");
        let mut outlined: Vec<Option<Outlined>> = Vec::new();
        for outline in frame.outlines {
            let of = |d: &Drawn| outline.models.contains(&(d.of as usize));
            let chosen: Vec<u32> = seen_by(&placed, &view, of).collect();
            let instances = outline.instances.iter().map(|i| &frame.instances[*i]);
            let items: Vec<Item> = instances.flat_map(|i| loaded.items(i)).collect();
            let items: Vec<&Item> = items.iter().filter(visible).collect();
            let spheres = chosen.iter().map(|at| ball(&placed[*at as usize]));
            let spheres = spheres.chain(items.iter().map(|i| sphere(i)));
            let border = outline.width.clamp(0.5, 8.0) + 1.0;
            let area = covered(&view, size, border, spheres);
            outlined.push(area.map(|area| Outlined {
                models: [Stage::MarkAll, Stage::MarkSeen].map(|stage| {
                    let chosen = chosen.iter().copied();
                    self.models
                        .batch(gpu, (stage, Some(0)), &placed, chosen, near, &mut rows)
                }),
                world: batch(items.into_iter(), &mut stream),
                area,
            }));
        }
        let clouds = if wire {
            Vec::new()
        } else {
            let seen = Scene {
                view: &view,
                size: inner,
                depth: &targets.depth,
                globals: &self.globals,
                eyes: &self.eyes.state,
                color: &targets.color,
                nothing: &self.nothing,
            };
            let (all, trails) = (frame.particles, frame.ribbons);
            self.particles
                .gather(&ctx, &self.layouts, &seen, &mut targets.layers, all, trails)
        };
        let glass = {
            let depth = |center| dot(sub(center, view.eye), view.forward);
            let mut all: Vec<(f32, Veil)> = items()
                .filter(|i| i.glass)
                .map(|i| (depth(i.center), Veil::World(i)))
                .collect();
            let models = seen(|d| d.blended);
            all.extend(models.map(|at| (depth(placed[at as usize].center), Veil::Model(at))));
            all.extend(clouds.iter().map(|c| (c.depth, Veil::Cloud(c))));
            all.sort_by(|(a, _), (b, _)| b.total_cmp(a));
            let mut runs: Vec<VeilBatch> = Vec::new();
            for run in all.chunk_by(|a, b| {
                matches!(
                    (&a.1, &b.1),
                    (Veil::World(_), Veil::World(_)) | (Veil::Model(_), Veil::Model(_))
                )
            }) {
                let world = run.iter().filter_map(|(_, v)| match v {
                    Veil::World(item) => Some(*item),
                    _ => None,
                });
                let models = run.iter().filter_map(|(_, v)| match v {
                    Veil::Model(at) => Some(*at),
                    _ => None,
                });
                let cloud = run.iter().find_map(|(_, v)| match v {
                    Veil::Cloud(cloud) => Some(*cloud),
                    _ => None,
                });
                runs.push(VeilBatch {
                    world: append(world, &mut stream),
                    models: self.models.batch(
                        gpu,
                        (scene_stage, None),
                        &placed,
                        models,
                        Order::AsGiven,
                        &mut rows,
                    ),
                    cloud,
                });
            }
            runs
        };

        part.end();
        let part = profiler::open!("to the card");
        self.instances.write(&self.ctx, &stream);
        self.placements.write(&self.ctx, &rows);
        self.pieces.write(&self.ctx, &pieces);
        self.spare = (stream, rows);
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
        let lined = frame.grid.is_some() || !frame.lines.is_empty();
        let marks = lined || outlined.iter().any(Option::is_some);
        let mut globals = pack_globals(frame, &view, sun, &maps, cells.rule, &loaded.volume, inner);
        if !self.lookup.1 {
            globals.grade[2][3] = 0.0;
        }
        globals.decals = listed;
        globals.decals[3] = f32::from(frame.ground_takes);
        globals.probes = rule.grids;
        globals.bounced = rule.bounced;
        globals.outlooks = rule.outlooks;
        if frame.cut {
            if let Some(mirrors) = &mut targets.mirrors {
                mirrors.forget();
            }
            if let Some(cells) = &mut targets.mist {
                cells.forget();
            }
            self.eyes.forget();
        }
        let mut light_kept = false;
        if let Some(nearby) = &mut targets.nearby {
            if globals.bounced[0] > 0.0 {
                if self.stills || frame.cut {
                    // Pictures that stand alone have nothing from others.
                    nearby.forget();
                }
                let lamps = &packed[placed_lamps..];
                let leading = first_glowing - placed_lamps;
                targets.now = nearby.turn(&ctx, &view, lamps, leading);
                light_kept = nearby.keeps();
            } else {
                nearby.forget();
            }
        }
        let seen_before = targets.mirrors.as_mut().and_then(|m| m.turn(&view));
        if seen_before.is_some() {
            let share = frame.environment.mirrors.min(1.0);
            let bare = f32::from(u8::from(frame.backdrop == Backdrop::Clear));
            globals.mirrors = [share, ROUGHEST, self.quality.mirrors as f32, bare];
        }
        globals.mist[3] = placed_lamps as f32;
        if let (Some(cells), Some(mist)) = (&mut targets.mist, &mist)
            && self.mist.ready()
        {
            cells.turn(&ctx, mist, globals.view_proj, &view, self.rays.pace());
            globals.mist[0] = 1.0;
        }
        globals.finish[2] = f32::from(u8::from(self.format.is_srgb()));
        globals.finish[3] = f32::from(u8::from(inner != size));
        if let (Some(air), None) = (frame.environment.sky.air, frame.environment.sky.panorama) {
            compute_sky(&mut globals, &air, &asked, &suns);
        }
        globals.clouds = self.clouds.numbers();
        globals.clouds[4][2] = f32::from(u8::from(targets.above.is_some()));
        globals.forward[3] = f32::from(u8::from(self.light == COMPACT));
        globals.air[3] = map_size as f32 / MAP_SIZE as f32;
        globals.sun_dir[3] = f32::from(u8::from(self.quality.depth));
        if !self.quality.occlusion {
            globals.finish[1] = 0.0;
        }
        if !self.quality.bloom {
            globals.post[1] = 0.0;
        }
        if self.quality.soft_shadows {
            // At zero shadows are not soft.
            globals.tint[2] = frame.environment.sun.size.clamp(1e-4, 0.2).tan();
        }
        if let Some(step) = step {
            (globals.before, globals.shift, globals.past) = (step.before, step.shift, step.past);
            // The picture has its full size once it is tone mapped, and covers all of it.
            globals.finish[3] = -1.0;
            if marks {
                queue.write_buffer(&self.steady, 0, bytemuck::bytes_of(&globals));
            }
            for column in globals.view_proj.as_chunks_mut::<4>().0 {
                column[0] += step.shift[0] * column[3];
                column[1] += step.shift[1] * column[3];
            }
        }
        // The same as that of `step` where it has a last picture.
        if let Some(before) = seen_before {
            globals.before = before;
        }
        queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&globals));
        if hides {
            self.hiding.need(&ctx.device);
            let places = self.placements.buffer.as_ref();
            let [x, y, z] = view.forward;
            let away = [x, y, z, -dot(view.eye, view.forward)];
            self.hiding
                .prepare(&ctx, &targets.far, (globals.view_proj, away), places);
        }
        if bounces || self.quality.occlusion {
            let figures = self.models.figures(&view, frame.models);
            queue.write_buffer(&self.figures, 0, bytemuck::bytes_of(&figures));
        }
        part.end();
        let part = profiler::open!("sky");
        let sky = Sky {
            // These come in later, and what is below the horizon counts as ground.
            ground: [0.0; 3],
            ambient: 1.0,
            below: [0.0; 3],
            disc: 0.0,
            ..frame.environment.sky
        };
        if all_clouds {
            // What they light needs them right away.
            let given = Given {
                globals: &self.globals,
                sky: self.atmosphere.picture(),
            };
            let mut encoder = ctx.device.create_command_encoder(&Default::default());
            self.clouds.make(&ctx, &mut encoder, given, true, 1.0, None);
            crate::submit(queue, Some(encoder.finish()));
            self.painted_as = None;
            self.painted.forget();
        }
        // The land around is part of a computed sky, and that is lit by the sun.
        let lit_by = if sky.air.is_some() {
            [above, suns.second().map_or([0.0; 3], |other| other.color)]
        } else {
            [[0.0; 3]; 2]
        };
        let light = (sky, sun, lit_by);
        let same = self.painted_as == Some(light);
        if sky.panorama.is_none() && !(same && !self.painted.is_partly_old()) {
            // While the sun creeps along, a few pictures share the work.
            let slowly = !self.stills
                && !frame.cut
                && self
                    .painted_as
                    .is_some_and(|old| is_much_like(&old, &light));
            if !slowly || !self.painted.is_partly_old() {
                self.painted_as = Some(light);
            }
            self.blurrer
                .paint(&self.ctx, &self.clouds.views, &mut self.painted, slowly);
        }
        part.end();
        let part = profiler::open!("rest");
        let matrices = maps.iter().map(|m| &m.matrix);
        let renewed_maps = || {
            let maps = renewed
                .iter()
                .map(|to| (&self.lamp_shadows.maps(to.light)[to.map], to));
            maps.zip(&tile_draws).enumerate()
        };
        let lamps = renewed_maps().map(|(_, ((map, _), _))| &map.view.matrix);
        let matrices = matrices.chain(lamps);
        while self.casters.len() < CASCADES + renewed.len() {
            let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("cascade"),
                size: size_of::<Caster>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let matrix = [buffer.as_entire_binding()];
            let group = bind(&ctx.device, "cascade", &self.layouts.caster, &matrix);
            self.casters.push((buffer, group));
        }
        // As `graph_eye` in graph.wgsl.
        let eye = if view.parallel {
            let [x, y, z] = view.forward.map(|v| -v);
            [x, y, z, view.looks_away(view.eye).max(1e-3)]
        } else {
            let [x, y, z] = view.eye;
            [x, y, z, 0.0]
        };
        for (i, ((buffer, _), matrix)) in self.casters.iter().zip(matrices).enumerate() {
            // The other maps outlive the frame, so nothing moves in them.
            let [x, z] = frame.environment.wind;
            let air = if i < CASCADES - 1 {
                [frame.time, x, z, frame.time]
            } else {
                [0.0, 0.0, 0.0, frame.time]
            };
            let caster = Caster {
                matrix: *matrix,
                air,
                eye,
            };
            queue.write_buffer(buffer, 0, bytemuck::bytes_of(&caster));
        }

        if let Some(turns) = &mut targets.turns {
            let moves = !displaced.is_empty() || !swayers.is_empty() || !grass.is_empty();
            if moves || self.waters.moves() {
                turns.need_movers(&ctx.device, inner);
            }
            if !clear_models.is_empty() || !glass.is_empty() || !sprites.is_empty() {
                turns.need_solid(&ctx.device, inner, self.light);
            }
        }

        let own = moved.iter().map(|m| m.shift.unwrap_or(Shift::NONE));
        for (buffer, shift) in self.shifts.iter().zip([Shift::NONE].into_iter().chain(own)) {
            queue.write_buffer(buffer, 0, bytemuck::bytes_of(&shift.packed(map_size)));
        }

        part.end();
        choose.end();

        // ---- Passes ----
        let record = profiler::open!("passes");
        let next = || {
            (ctx.device).create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("scene"),
            })
        };
        let mut encoder = next();
        // To translate all that for the driver takes longer than anything else here, so several
        // threads do it, each a part, and begin while the rest is still recorded.
        let mut parts_done = Vec::new();
        let translate = |part: wgpu::CommandEncoder| {
            threads::Pool::shared().later(move || {
                let zone = profiler::open!("driver: a part");
                let done = part.finish();
                zone.end();
                done
            })
        };
        if let Some(timer) = &mut self.timer {
            timer.begin(&ctx, self.bounce.groups());
        }
        self.models.bend(&mut encoder);
        let loader = self.models.loader();
        self.grounds
            .refresh(&ctx, &self.layouts, loader, &spreads, &mut encoder);
        let stamps = Timer::stamps(self.timer.as_ref());
        if weather.is_some() {
            let given = Given {
                globals: &self.globals,
                sky: self.atmosphere.picture(),
            };
            let pace = self.rays.pace();
            (self.clouds).make(&ctx, &mut encoder, given, false, pace, Some(stamps));
        }
        self.models.choose(&mut encoder, stamps);
        self.hiding.before(&mut encoder, stamps);
        self.bounce.run(&mut encoder, &targets.before, stamps);
        let models = &self.models;
        let draws = std::cell::Cell::new(0_u32);
        // Ends a part once there is enough in it to be worth a thread.
        let cut_at = std::cell::Cell::new(0_u32);
        // What costs as much to hand over as so many draws, but is none.
        let besides = std::cell::Cell::new(0_u32);
        let cut = |encoder: &mut wgpu::CommandEncoder, done: &mut Vec<Later<_>>| {
            let all = draws.get() + besides.get();
            if all - cut_at.get() >= WORTH_A_THREAD {
                cut_at.set(all);
                done.push(translate(std::mem::replace(encoder, next())));
            }
        };
        let supply = |revealed| {
            let placements = self.placements.buffer.as_ref()?;
            Some(From {
                placements,
                lists: self.hiding.lists(),
                revealed,
            })
        };
        let draw_models = |pass: &mut wgpu::RenderPass, stage, batches: &[ModelBatch]| {
            if let Some(from) = supply(false) {
                draws.set(draws.get() + batches.len() as u32);
                let list = match stage {
                    Stage::Shadow | Stage::Depth => &solids,
                    _ => &placed,
                };
                models.draw(pass, stage, list, batches, from);
            }
        };
        let draw_plants = |pass: &mut wgpu::RenderPass, stage, batches: &[ModelBatch]| {
            if let Some(from) = supply(false) {
                draws.set(draws.get() + batches.len() as u32);
                models.draw(pass, stage, &shapes.list, batches, from);
            }
        };
        let draw_ground = |pass: &mut wgpu::RenderPass, stage, batches: &[GroundBatch]| {
            draws.set(draws.get() + batches.len() as u32);
            let pieces = self.pieces.buffer.as_ref();
            self.grounds.draw(pass, stage, batches, pieces, lacks);
        };
        let draw_all = |pass: &mut wgpu::RenderPass, batches: &[Batch]| {
            let Some(instances) = &self.instances.buffer else {
                return;
            };
            pass.set_vertex_buffer(1, instances.slice(..));
            for b in batches {
                draws.set(draws.get() + 1);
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

        let draw_casters = |pass: &mut wgpu::RenderPass, casters: &Casters| {
            pass.set_pipeline(&p.shadow);
            draw_all(pass, &casters.world);
            draw_models(pass, Stage::Shadow, &casters.models);
            draw_plants(pass, Stage::Shadow, &casters.plants);
            draw_ground(pass, Stage::Shadow, &casters.ground);
        };
        // Has a pass draw only a part of a map.
        let aim = |pass: &mut wgpu::RenderPass,
                   place: lamps::Place,
                   Rect([left, top, right, bottom]): Rect| {
            let lamps::Place { x, y, size, .. } = place;
            pass.set_viewport(x as f32, y as f32, size as f32, size as f32, 0.0, 1.0);
            pass.set_scissor_rect(x + left, y + top, right - left, bottom - top);
        };
        for layer in 0..LAMP_LAYERS as u32 {
            let mut here = renewed_maps().filter(|(_, ((map, _), _))| map.place.layer == layer);
            let Some(first) = here.next() else {
                continue;
            };
            let fresh = (renewed_maps())
                .filter(|(_, ((map, _), _))| map.place.layer == layer)
                .filter_map(|(i, ((map, _), (fresh, _)))| Some((i, map, fresh.as_ref()?)));
            let mut fresh = fresh.peekable();
            if let (Some(_), Some(copy)) = (fresh.peek(), &self.still_lamps) {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("lamp shadows of what stands still"),
                    color_attachments: &[],
                    depth_stencil_attachment: Some(depth_target(
                        &copy.layers[layer as usize],
                        None,
                        true,
                    )),
                    timestamp_writes: stamps.pass(Part::LampShadows),
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                for (i, map, casters) in fresh {
                    aim(&mut pass, map.place, Rect::all(map.place.size));
                    pass.set_bind_group(0, &self.casters[CASCADES + i].1, &[]);
                    pass.set_pipeline(&p.wipe);
                    pass.draw(0..3, 0..1);
                    draw_casters(&mut pass, casters);
                }
            }
            let empty = self.lamp_shadows.only_holds(layer, &renewed);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("lamp shadows"),
                color_attachments: &[],
                depth_stencil_attachment: Some(depth_target(
                    &self.shadow_layers[CASCADES + layer as usize],
                    empty.then_some(1.0),
                    true,
                )),
                timestamp_writes: stamps.pass(Part::LampShadows),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            for (i, ((map, to), (_, casters))) in std::iter::once(first).chain(here) {
                let Some(all) = to.parts.iter().copied().reduce(Rect::with) else {
                    continue;
                };
                let copy = to.still.as_ref().and(self.still_lamps.as_ref());
                let caster = &self.casters[CASCADES + i].1;
                if let Some(copy) = copy {
                    pass.set_pipeline(&p.keep);
                    pass.set_bind_group(0, &copy.groups[layer as usize], &[]);
                } else {
                    pass.set_pipeline(&p.wipe);
                    pass.set_bind_group(0, caster, &[]);
                }
                if copy.is_some() || !empty {
                    for part in &to.parts {
                        aim(&mut pass, map.place, *part);
                        pass.draw(0..3, 0..1);
                    }
                }
                // Between those parts everything is there already.
                aim(&mut pass, map.place, all);
                pass.set_bind_group(0, caster, &[]);
                draw_casters(&mut pass, casters);
            }
            drop(pass);
            cut(&mut encoder, &mut parts_done);
        }
        let parts = [Part::NearShadow, Part::MiddleShadow, Part::FarShadow];
        let shadow_pass =
            |encoder: &mut wgpu::CommandEncoder, to: &wgpu::TextureView, clear, part| {
                let mut pass = encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("shadow"),
                        color_attachments: &[],
                        depth_stencil_attachment: Some(depth_target(to, clear, true)),
                        timestamp_writes: stamps.pass(part),
                        occlusion_query_set: None,
                        multiview_mask: None,
                    })
                    .forget_lifetime();
                let side = map_size as f32;
                pass.set_viewport(0.0, 0.0, side, side, 0.0, 1.0);
                pass.set_scissor_rect(0, 0, map_size, map_size);
                pass
            };
        let only = |pass: &mut wgpu::RenderPass, Rect([left, top, right, bottom]): Rect| {
            pass.set_scissor_rect(left, top, right - left, bottom - top);
        };
        let from = |shift: usize, before: &wgpu::TextureView| {
            let shift = self.shifts[shift].as_entire_binding();
            let entries = [shift, wgpu::BindingResource::TextureView(before)];
            bind(&ctx.device, "kept shadows", &self.layouts.kept, &entries)
        };
        // The far map first: it borrows the room in which the others move on.
        let mut still_layers = self.still_layers.clone();
        for (map, moved) in moved.iter().enumerate().rev() {
            cut(&mut encoder, &mut parts_done);
            let part = parts[map];
            let live = &self.shadow_layers[map];
            if !moved.keeps {
                let mut pass = shadow_pass(&mut encoder, live, Some(1.0), part);
                pass.set_bind_group(0, &self.casters[map].1, &[]);
                draw_casters(&mut pass, &moved.movers);
                continue;
            }
            let room = &still_layers[far];
            let held = if map == far { live } else { &still_layers[map] };
            let to = if moved.shift.is_some() { room } else { held };
            if moved.shift.is_some() || !moved.fresh.is_empty() {
                let whole = |(place, _): &(Rect, Casters)| *place == Rect::all(map_size);
                let whole = moved.fresh.iter().any(whole);
                let clear = (whole || moved.shift.is_some()).then_some(1.0);
                let mut pass = shadow_pass(&mut encoder, to, clear, part);
                if moved.shift.is_some() && !whole {
                    pass.set_pipeline(&p.keep);
                    pass.set_bind_group(0, &from(1 + map, held), &[]);
                    pass.draw(0..3, 0..1);
                }
                pass.set_bind_group(0, &self.casters[map].1, &[]);
                for (place, casters) in &moved.fresh {
                    only(&mut pass, *place);
                    if !whole {
                        pass.set_pipeline(&p.wipe);
                        pass.draw(0..3, 0..1);
                    }
                    draw_casters(&mut pass, casters);
                }
            }
            if map == far {
                if moved.shift.is_some() {
                    let mut pass = shadow_pass(&mut encoder, live, Some(1.0), part);
                    pass.set_pipeline(&p.keep);
                    pass.set_bind_group(0, &from(0, room), &[]);
                    pass.draw(0..3, 0..1);
                }
                continue;
            }
            if !moved.mixed.is_empty() {
                let mut pass = shadow_pass(&mut encoder, live, None, part);
                pass.set_pipeline(&p.keep);
                pass.set_bind_group(0, &from(0, to), &[]);
                for place in &moved.mixed {
                    only(&mut pass, *place);
                    pass.draw(0..3, 0..1);
                }
                only(&mut pass, Rect::all(map_size));
                pass.set_bind_group(0, &self.casters[map].1, &[]);
                draw_casters(&mut pass, &moved.movers);
            }
            if moved.shift.is_some() {
                still_layers.swap(map, far);
            }
        }

        cut(&mut encoder, &mut parts_done);
        let shades = lit && globals.finish[1] > 0.0;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("depth"),
                color_attachments: &[],
                depth_stencil_attachment: Some(depth_target(&targets.depth, Some(0.0), true)),
                timestamp_writes: stamps.pass(Part::Depth),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&p.depth);
            pass.set_bind_group(0, &self.globals_only, &[]);
            if !wire {
                draw_all(&mut pass, &solid);
                draw_models(&mut pass, Stage::Depth, &deep_models);
                draw_plants(&mut pass, Stage::Depth, &planted.deep);
                draw_ground(&mut pass, Stage::Depth, &ground);
            }
        }
        let full = |encoder: &mut wgpu::CommandEncoder,
                    label,
                    pipeline: &wgpu::RenderPipeline,
                    from: &wgpu::BindGroup,
                    to: &wgpu::TextureView,
                    part,
                    load| {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(color_target(to, load))],
                depth_stencil_attachment: None,
                timestamp_writes: stamps.pass(part),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, from, &[]);
            pass.draw(0..3, 0..1);
        };
        let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
        let measure = |encoder: &mut wgpu::CommandEncoder, part| {
            let (from, to) = (&targets.distance_from, &targets.distance);
            full(encoder, "distance", &p.distance, from, to, part, clear);
        };
        if hides {
            measure(&mut encoder, Part::Hidden);
            self.hiding.measure(&mut encoder, &targets.far, stamps);
            models.reveal(&mut encoder, stamps);
            self.hiding.after(&mut encoder, stamps);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("depth of what is revealed"),
                color_attachments: &[],
                depth_stencil_attachment: Some(depth_target(&targets.depth, None, true)),
                timestamp_writes: stamps.pass(Part::Depth),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.globals_only, &[]);
            if let Some(from) = supply(true) {
                draws.set(draws.get() + deep_models.len() as u32);
                models.draw(&mut pass, Stage::Depth, &solids, &deep_models, from);
            }
        }
        cut(&mut encoder, &mut parts_done);
        let enc = &mut encoder;
        let gathers = (targets.nearby.as_ref()).filter(|_| globals.bounced[0] > 0.0);
        let part = Part::Occlusion;
        let clouded = targets.shown.clouded;
        if shades || gathers.is_some() || mirrored || wet || globals.mist[0] > 0.0 || clouded {
            measure(enc, part);
        }
        if let Some(above) = &mut targets.above {
            let given = Given {
                globals: &self.globals,
                sky: self.atmosphere.picture(),
            };
            let pace = self.rays.pace();
            (self.clouds).look(&ctx, enc, given, above, &view, self.stills, pace, stamps);
        }
        if shades {
            let [rough, smooth] = &targets.occlusion;
            let from = &targets.occlusion_from;
            full(enc, "occlusion", &p.occlusion, from, rough, part, clear);
            let from = &targets.blur_from;
            full(enc, "occlusion blur", &p.blur, from, smooth, part, clear);
        }
        if let Some(nearby) = gathers {
            self.bounce
                .gather(&ctx, enc, &targets.before, nearby, stamps);
        } else if let Some(nearby) = targets.nearby.as_ref().filter(|_| shades) {
            // The scene pass reads it there even as long as shaders for bounced light are not ready.
            let [.., open] = &nearby.views[targets.now];
            let [from, to] = [&targets.occlusion[1], open].map(wgpu::TextureView::texture);
            enc.copy_texture_to_texture(from.as_image_copy(), to.as_image_copy(), from.size());
        }
        if let Some(cells) = targets.mist.as_ref().filter(|_| globals.mist[0] > 0.0) {
            self.mist.fill(enc, &targets.before, cells, stamps);
        }
        if let Some(mirrors) = &targets.mirrors {
            mirrors.measure(enc, p, stamps);
        }
        if let Some(all) = targets.glances.as_ref().filter(|_| glances) {
            {
                let mut pass = all.draw(enc, stamps);
                pass.set_bind_group(0, &targets.glancing, &[]);
                pass.set_bind_group(1, &loaded.bindings, &[]);
                draw_models(&mut pass, Stage::Glance, &smooth_models);
            }
            self.bounce
                .glance(&ctx, enc, &targets.glancing, all, stamps);
        }

        let blades = grass.iter().map(|patch| patch.count).sum();
        self.grass.grow(
            &ctx,
            enc,
            &self.layouts,
            [&targets.frame[targets.now], &loaded.bindings],
            &grass,
            |away| globals.right[3] * if view.parallel { 1.0 } else { away },
            self.quality.plants,
            stamps,
        );
        besides.set(grass.len() as u32);
        let backdrop = match frame.backdrop {
            Backdrop::Sky => clear,
            Backdrop::Clear => wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        };
        let twice = !clear_models.is_empty() && !wire;
        // Particles read the depth that solid things have left, so it must not change any more.
        let apart = !clouds.is_empty();
        // Glass and the like, when what lies behind it has to be known by itself.
        let covers = !glass.is_empty() || !sprites.is_empty();
        let split = adds && covers && !twice && !apart && !wire;
        // Something reads the depth later on.
        let marked = marks || adds;
        let veils = |pass: &mut wgpu::RenderPass, runs: &[VeilBatch]| {
            for run in runs {
                let glass = mesh_pipeline.filter(|_| wire).or_else(|| p.glass.get());
                if let Some(glass) = glass.filter(|_| !run.world.is_empty()) {
                    pass.set_pipeline(glass);
                    draw_all(pass, &run.world);
                }
                draw_models(pass, scene_stage, &run.models);
            }
        };
        // The lens reads how far away everything is.
        let focus = frame.environment.post.focus.as_ref();
        let focus = focus.filter(|_| self.quality.focus);
        let focus = focus.filter(|_| frame.display == Display::Lit && !view.parallel);
        let last = |pass: &mut wgpu::RenderPass| {
            if let (Some(buffer), false) = (&self.sprites.buffer, sprites.is_empty() || wire) {
                pass.set_pipeline(&p.sprite);
                pass.set_vertex_buffer(0, buffer.slice(..));
                pass.draw(0..4, 0..sprites.len() as u32);
            }
        };
        cut(enc, &mut parts_done);
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene"),
                color_attachments: &[Some(color_target(&targets.color, backdrop))],
                depth_stencil_attachment: Some(depth_target(
                    &targets.depth,
                    None,
                    twice || apart || marked || wet || focus.is_some(),
                )),
                timestamp_writes: stamps.pass(Part::Solid),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &targets.frame[targets.now], &[]);
            pass.set_bind_group(1, &loaded.bindings, &[]);
            let sky = |pass: &mut wgpu::RenderPass| {
                if frame.backdrop == Backdrop::Sky {
                    pass.set_pipeline(&p.sky);
                    pass.draw(0..3, 0..1);
                }
            };
            // Edges leave no depth that would keep the sky behind them.
            if wire {
                sky(&mut pass);
            }
            // Grass first: it hides ground that would be expensive to shade.
            if !grass.is_empty() {
                self.grass.draw(&mut pass, &p.blades, f32::INFINITY);
            }
            if let Some(pipeline) = mesh_pipeline {
                pass.set_pipeline(pipeline);
                draw_all(&mut pass, &solid);
            }
            draw_models(&mut pass, scene_stage, &solid_models);
            draw_plants(&mut pass, scene_stage, &planted.lit);
            draw_ground(&mut pass, scene_stage, &ground);
            if wire {
                draw_models(&mut pass, scene_stage, &clear_models);
            } else {
                sky(&mut pass);
            }
            if !twice && !apart && !split && !wet {
                veils(&mut pass, &glass);
                last(&mut pass);
            }
        }
        cut(enc, &mut parts_done);
        let basin = Basin {
            color: &targets.color,
            depth: &targets.depth,
            distance: &targets.distance,
            frame: &targets.frame[targets.now],
            world: &loaded.bindings,
        };
        if let (true, Some((_, first))) = (wet, &targets.behind) {
            let times = || stamps.pass(Part::Water);
            if let Some([x, y, width, height]) = self.waters.seen(inner) {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("behind water"),
                    color_attachments: &[Some(color_target(first, clear))],
                    timestamp_writes: times(),
                    ..Default::default()
                });
                pass.set_scissor_rect(x, y, width, height);
                pass.set_pipeline(&p.resolve);
                pass.set_bind_group(0, &targets.resolve_from, &[]);
                pass.draw(0..3, 0..1);
            }
            let count = self.waters.lay(gpu, enc, &basin, (sampling, lacks), times);
            draws.set(draws.get() + count);
        }
        let solid_scene = (targets.turns.as_ref()).and_then(|turns| turns.solid.as_ref());
        let solid_scene = solid_scene.filter(|_| twice || apart || split);
        if let Some((copy, _)) = solid_scene {
            enc.copy_texture_to_texture(
                targets.color_texture.as_image_copy(),
                copy.as_image_copy(),
                copy.size(),
            );
        }
        let dims = wet && self.waters.is_around_eye();
        // Glass and the like have their own pass where something has to know what is behind them.
        if twice || split || (wet && !apart) {
            if let (true, Some((copy, first))) = (twice, &targets.behind) {
                let from = &targets.resolve_from;
                full(enc, "resolve", &p.resolve, from, first, Part::Clear, clear);
                models.pipelines().halve(&ctx, &self.layouts, enc, copy);
            }
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("see-through"),
                color_attachments: &[Some(color_target(&targets.color, wgpu::LoadOp::Load))],
                depth_stencil_attachment: Some(depth_target(
                    &targets.depth,
                    None,
                    apart || marked || dims || focus.is_some(),
                )),
                timestamp_writes: stamps.pass(Part::Clear),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &targets.frame[targets.now], &[]);
            pass.set_bind_group(1, &loaded.bindings, &[]);
            draw_models(&mut pass, Stage::Scene, &clear_models);
            if !apart {
                veils(&mut pass, &glass);
                last(&mut pass);
            }
        }
        let mut front = None;
        if apart {
            // Neighbours of the same kind: clouds of one size, and everything else.
            let kind = |run: &VeilBatch| run.cloud.map(|c| c.half);
            let groups: Vec<_> = glass.chunk_by(|a, b| kind(a) == kind(b)).collect();
            self.particles.prepare(enc, &targets.layers, &clouds);
            let mut at = 0;
            while at < groups.len() {
                let clouds: Vec<&Cloud> = groups[at].iter().filter_map(|r| r.cloud).collect();
                let layer = clouds
                    .first()
                    .and_then(|c| targets.layers[usize::from(c.half)].as_ref());
                at += usize::from(!clouds.is_empty());
                let next = groups.get(at).filter(|g| kind(&g[0]).is_none());
                at += usize::from(next.is_some());
                let ends = at == groups.len();
                // With nothing in front, the layer can wait until the samples become one.
                let waits = ends && next.is_none() && sprites.is_empty() && !adds && !dims;
                if let Some(layer) = layer {
                    draws.set(draws.get() + clouds.len() as u32);
                    let world = [&targets.frame[targets.now], &loaded.bindings];
                    let times = stamps.pass(Part::Clear);
                    self.particles.fill(enc, layer, world, &clouds, times);
                    if waits {
                        front = Some((layer, clouds));
                        break;
                    }
                }
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("see-through"),
                    color_attachments: &[Some(color_target(&targets.color, wgpu::LoadOp::Load))],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &targets.depth,
                        depth_ops: None,
                        stencil_ops: None,
                    }),
                    timestamp_writes: stamps.pass(Part::Clear),
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                if let Some(layer) = layer {
                    self.particles.lay(&mut pass, layer, &clouds);
                    pass.set_scissor_rect(0, 0, inner.0, inner.1);
                }
                pass.set_bind_group(0, &targets.frame[targets.now], &[]);
                pass.set_bind_group(1, &loaded.bindings, &[]);
                veils(&mut pass, next.map_or(&[], |g| *g));
                if ends {
                    last(&mut pass);
                }
            }
        }
        if dims {
            let times = stamps.pass(Part::Water);
            let mut count = self.waters.dim(gpu, enc, &basin, (sampling, lacks), times);
            if let Some((_, solid)) = solid_scene {
                // Water around the eye is no reason to forget what is behind it.
                let basin = Basin {
                    color: solid,
                    ..basin
                };
                let times = stamps.pass(Part::Water);
                count += self.waters.dim(gpu, enc, &basin, (sampling, lacks), times);
            }
            draws.set(draws.get() + count);
        }

        // Sharp edges before something blurred need several samples, so where pictures add up the lens
        // comes before that.
        let mut seen_through = |enc: &mut wgpu::CommandEncoder, color: &wgpu::TextureView| {
            focus.map(|focus| {
                let sharp = Sharp {
                    color,
                    depth: &targets.depth,
                    size: inner,
                    sampling,
                    light: self.light,
                };
                let by = (focus, &view, &self.globals);
                focused(&mut self.lens, &ctx, enc, sharp, by, stamps)
            })
        };
        let mut passed = None;
        let turn = self.temporal.as_ref().map_or(0, Temporal::turn);
        if let (Some(temporal), Some(turns), Some(adding)) =
            (&self.temporal, &targets.turns, &p.adding)
        {
            // Depth, and what else has to be there, is final by now.
            let moves = grass.iter().any(|patch| patch.away < sways);
            let moves = moves || !displaced.is_empty() || !swayers.is_empty();
            let moves = moves || self.waters.moves();
            let ways = turns.movers.as_ref().filter(|_| moves && !wire);
            if let Some(ways) = ways {
                let empty = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("movers"),
                    color_attachments: &[Some(color_target(ways, empty))],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &targets.depth,
                        depth_ops: None,
                        stencil_ops: None,
                    }),
                    timestamp_writes: stamps.pass(Part::Past),
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_bind_group(0, &self.globals_only, &[]);
                if let Some(placements) = &self.placements.buffer {
                    models.draw_moved(&mut pass, &solids, &displaced, placements);
                    models.draw_moved(&mut pass, &shapes.list, &swayers, placements);
                }
                draws.set(draws.get() + (displaced.len() + swayers.len()) as u32);
                if grass.iter().any(|patch| patch.away < sways) {
                    self.grass.draw(&mut pass, &adding.blades, sways);
                }
                let kind = (sampling, lacks);
                let count = self.waters.draw_moved(gpu, &mut pass, &basin, kind);
                draws.set(draws.get() + count);
            }
            use wgpu::BindingResource::{Sampler, TextureView};
            let (none, part) = (&self.nothing, Part::Past);
            let from = bind(
                &ctx.device,
                "past",
                &self.layouts.past,
                &[
                    self.globals.as_entire_binding(),
                    TextureView(&targets.depth),
                    TextureView(&targets.color),
                    TextureView(ways.unwrap_or(none)),
                    TextureView(solid_scene.map_or(none, |(_, view)| view)),
                    TextureView(temporal.was.as_ref().unwrap_or(none)),
                    Sampler(&self.clamped),
                    self.eyes.state.as_entire_binding(),
                ],
            );
            let to = &turns.ways[turn];
            full(enc, "past", &adding.past, &from, to, part, clear);
            let blurred = seen_through(enc, &targets.color);
            let from = bind(
                &ctx.device,
                "upscale",
                &self.layouts.upscale,
                &[
                    self.globals.as_entire_binding(),
                    TextureView(blurred.as_ref().unwrap_or(&targets.color)),
                    TextureView(to),
                    TextureView(&temporal.pictures[1 - turn]),
                    Sampler(&self.clamped),
                    self.eyes.state.as_entire_binding(),
                    TextureView(&temporal.counts[1 - turn]),
                ],
            );
            let to = &temporal.pictures[turn];
            temporal.add(enc, &adding.upscale, &from, stamps);
            let open = frame.environment.post.shutter;
            if open > 0.0 && self.quality.shutter && frame.display == Display::Lit {
                let moving = Moving {
                    picture: to,
                    depth: &targets.depth,
                    movers: ways.unwrap_or(none),
                    sizes: [size, inner],
                    light: self.light,
                };
                let by = (open, &self.globals);
                passed = Some(smeared(&mut self.shutter, &ctx, enc, moving, by, stamps));
            }
        }
        if let Some(resolved) = &targets.resolved {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("resolve"),
                color_attachments: &[Some(color_target(resolved, clear))],
                timestamp_writes: stamps.pass(Part::Resolve),
                ..Default::default()
            });
            pass.set_pipeline(&p.resolve);
            pass.set_bind_group(0, &targets.resolve_from, &[]);
            pass.draw(0..3, 0..1);
            if let Some((layer, clouds)) = &front {
                self.particles.resolve(&mut pass, layer, clouds);
            }
        }
        let blurred = (targets.resolved.as_ref()).and_then(|sharp| seen_through(enc, sharp));
        let blurred = passed.or(blurred);
        if let Some(mirrors) = &targets.mirrors {
            let pipelines = models.pipelines();
            mirrors.keep(enc, turn, (&ctx, &self.layouts), pipelines, stamps);
        }
        if eyes::wanted(&frame.environment.post) && frame.display == Display::Lit {
            let post = (&frame.environment.post, frame.time);
            // Where pictures add up the samples of this one say as well how bright it is, and are fewer to read.
            let resolved = blurred.as_ref().or(targets.resolved.as_ref());
            let picture = resolved.unwrap_or(&targets.color);
            self.eyes.look(&ctx, enc, (picture, !adds), post, stamps);
        }
        let blooms = globals.post[1] > 0.0;
        let levels = if blooms { targets.bloom.len() } else { 0 };
        let blurred = blurred.map(|picture| {
            let ending = Ending {
                ctx: &ctx,
                layouts: &self.layouts,
                globals: &self.globals,
                sampler: &self.clamped,
                eyes: &self.eyes,
                bloom: &targets.bloom[0],
                overlay: &targets.overlay.texture,
                lookup: &self.lookup.0,
            };
            let counts = self.temporal.as_ref().map(|t| &t.counts[turn]);
            let present = ending.of(&picture, counts.unwrap_or(&self.nothing));
            (ending.bright(&picture), present)
        });
        let (bright, present) = match &blurred {
            Some((bright, present)) => (bright, present),
            None => (&targets.bright_from[turn], &targets.present_from[turn]),
        };
        let sources = std::iter::once(bright).chain(&targets.bloom_from);
        let steps = sources.zip(&targets.bloom);
        for (i, (from, to)) in steps.take(levels).enumerate() {
            let pipeline = if i == 0 { &p.bright } else { &p.shrink };
            full(enc, "bloom down", pipeline, from, to, Part::Bloom, clear);
        }
        for i in (1..levels).rev() {
            let (from, to) = (&targets.bloom_from[i], &targets.bloom[i - 1]);
            let load = wgpu::LoadOp::Load;
            full(enc, "bloom up", &p.grow, from, to, Part::Bloom, load);
        }
        full(
            enc,
            "present",
            &p.present,
            present,
            target,
            Part::Present,
            clear,
        );
        let canvas = Canvas {
            globals: if adds { &self.steady } else { &self.globals },
            depth: &targets.depth,
            nothing: &self.nothing,
            sampler: &self.clamped,
            target,
            size,
        };
        if lined {
            let what = (frame.grid.as_ref(), frame.lines);
            let times = stamps.pass(Part::Marks);
            self.marks
                .draw(&ctx, &self.layouts, enc, &canvas, what, times);
        }
        for (i, (outline, shape)) in frame.outlines.iter().zip(&outlined).enumerate() {
            let (Some(shape), Some(mask)) = (shape, &targets.mask) else {
                continue;
            };
            {
                let seen = targets.shape_from.as_ref();
                let depth = seen.is_none().then_some(&targets.depth);
                let mut pass = mask.begin(enc, depth);
                pass.set_bind_group(0, seen.unwrap_or(&self.globals_only), &[]);
                let stages = [Stage::MarkAll, Stage::MarkSeen];
                for ((pipeline, stage), models) in p.shape.iter().zip(stages).zip(&shape.models) {
                    if !shape.world.is_empty() {
                        pass.set_pipeline(pipeline);
                        draw_all(&mut pass, &shape.world);
                    }
                    draw_models(&mut pass, stage, models);
                }
            }
            let what = (i + 1, outline, mask, shape.area);
            let times = stamps.pass(Part::Marks);
            self.marks
                .outline(&ctx, &self.layouts, enc, &canvas, what, times);
        }

        if let Some(timer) = &self.timer {
            timer.resolve(&mut encoder);
        }
        record.end();
        let hand_over = profiler::open!("hand over");
        let waits = profiler::open!("for the driver");
        let last = encoder.finish();
        // What no thread has begun yet is done here.
        let mut commands: Vec<_> = parts_done.into_iter().map(Later::wait).collect();
        commands.push(last);
        waits.end();
        crate::submit(queue, commands);
        hand_over.end();
        if let Some(timer) = &mut self.timer {
            timer.submitted();
        }
        self.still_layers = still_layers;
        self.models.submitted();
        self.hiding.submitted();
        if let (Some(temporal), Some(turns)) = (&mut self.temporal, &targets.turns) {
            temporal.end(view, frame.time, turns.ways[turn].clone());
        }
        let triangles = |b: &Batch| b.shape.triangles() * b.instances.len() as u64;
        let veiled = glass.iter().flat_map(|run| &run.world);
        let veiled_models = glass.iter().flat_map(|run| &run.models);
        let model_triangles = solid_models
            .iter()
            .chain(&clear_models)
            .chain(veiled_models)
            .map(|b| Models::triangles(&placed, b));
        let model_triangles = model_triangles.sum::<u64>();
        let left_out = if hides { self.hiding.left_out } else { 0 };
        let model_triangles = model_triangles.saturating_sub(left_out) + self.models.chosen();
        let drawn_to = moved.iter().filter(|m| m.changes()).count();
        let plants = planted.lit.iter();
        let plant_triangles = plants.map(|b| Models::triangles(&shapes.list, b));
        self.stats = SceneStats {
            triangles: solid.iter().chain(veiled).map(triangles).sum::<u64>()
                + model_triangles
                + plant_triangles.sum::<u64>()
                + ground.iter().map(GroundBatch::triangles).sum::<u64>(),
            draws: draws.get(),
            blades,
            plants: planted.copies,
            lamp_maps: renewed.len() as u32,
            left_out: rule.left_out,
            light_kept,
            sun_maps: drawn_to as u32,
            loads: self.stats.loads,
            compiling,
            decals: listed[2] as u32,
            track_points: if wire { 0 } else { self.decals.sent },
        };
        self.shapes = Some(shapes);
    }

    fn create_targets(&self, shown: Shown) -> Targets {
        let Shown {
            size,
            inner,
            sampling,
            surrounded,
            mirrored,
            glances,
            columns,
            clouded,
        } = shown;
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
        let samples = sampling.count();
        let color_texture = make(
            "scene color",
            full,
            self.light,
            samples,
            read | wgpu::TextureUsages::COPY_SRC,
            1,
        );
        let color = color_texture.create_view(&Default::default());
        let depth = view(make("scene depth", full, DEPTH, samples, read, 1));
        let adds = sampling == Sampling::One;
        let distance = view(make("scene distance", half, DISTANCE, 1, read, 1));
        let occlusion = ["occlusion", "occlusion blurred"].map(|label| {
            view(make(
                label,
                half,
                OCCLUSION,
                1,
                read | wgpu::TextureUsages::COPY_SRC,
                1,
            ))
        });

        // Where pictures add up it is made from one of the full size, and still no larger.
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
        let l = &self.layouts;
        let nearby = self
            .bounce
            .nearby(device, half, [&distance, &occlusion[1]], &self.figures);
        let which = sampling as usize;
        let resolved = (!adds).then(|| view(make("scene resolved", full, self.light, 1, read, 1)));
        let finished = match (&resolved, &self.temporal) {
            (Some(resolved), _) => std::slice::from_ref(resolved),
            (None, Some(temporal)) => &temporal.pictures[..],
            (None, None) => &[],
        };
        let glows = |from: &wgpu::TextureView| {
            let what = [TextureView(from), Sampler(&self.clamped)];
            bind(device, "bloom", &l.bloom, &what)
        };
        let mirrors = mirrored.then(|| {
            let kept = finished.iter().map(glows).collect();
            Mirrors::new(
                &self.ctx,
                l,
                inner,
                (&distance, kept),
                &self.globals,
                self.light,
            )
        });
        let ending = Ending {
            ctx: &self.ctx,
            layouts: l,
            globals: &self.globals,
            sampler: &self.clamped,
            eyes: &self.eyes,
            bloom: &bloom[0],
            overlay: &overlay,
            lookup: &self.lookup.0,
        };
        let nothing = &self.nothing;
        let mist = (columns > 0).then(|| self.mist.cells(&self.ctx, columns, &distance));
        let glances = glances.then(|| self.bounce.glances(device, half)).flatten();
        let above = clouded.then(|| Above::new(device, half, &distance));
        let near = (
            nearby.as_ref(),
            mirrors.as_ref(),
            mist.as_ref(),
            glances.as_ref(),
            above.as_ref(),
        );
        let sees = (None, mirrors.as_ref(), None, None, None);
        let none = (None, None, None, None, None);
        Targets {
            shown,
            turns: adds.then(|| Turns::new(device, inner)),
            shape_from: adds.then(|| {
                let what = [self.steady.as_entire_binding(), TextureView(&depth)];
                bind(device, "shape", &l.distance[which], &what)
            }),
            behind: None,
            mask: None,
            layers: [None, None],
            frame: self.frame_groups(&occlusion[1], nothing, near, surrounded),
            before: self.frame_group(nothing, nothing, none, 0, surrounded),
            now: 0,
            glancing: self.frame_group(nothing, nothing, sees, 0, surrounded),
            glances,
            nearby,
            mirrors,
            mist,
            above,
            occlusion_from: bind(
                device,
                "occlusion",
                &l.occlusion,
                &[
                    globals.clone(),
                    TextureView(&distance),
                    self.lights[0].as_entire_binding(),
                    self.lights[1].as_entire_binding(),
                    self.figures.as_entire_binding(),
                ],
            ),
            distance_from: bind(
                device,
                "distance",
                &l.distance[which],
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
                &l.resolve[which],
                &[
                    TextureView(&color),
                    globals.clone(),
                    self.eyes.state.as_entire_binding(),
                ],
            ),
            bright_from: finished.iter().map(|from| ending.bright(from)).collect(),
            bloom_from: bloom.iter().map(glows).collect(),
            present_from: finished
                .iter()
                .enumerate()
                .map(|(i, finished)| {
                    let counts = self.temporal.as_ref().filter(|_| adds);
                    ending.of(finished, counts.map_or(&self.nothing, |t| &t.counts[i]))
                })
                .collect(),
            // New textures read as zero, so an empty overlay is already on the GPU.
            overlay: Overlay {
                texture: overlay,
                shown: vec![0; size.0 as usize * size.1 as usize * 4],
                blank: true,
            },
            color_texture,
            color,
            far: self
                .hiding
                .far(device, (half.width, half.height), &distance),
            depth,
            distance,
            occlusion,
            resolved,
            bloom,
        }
    }
}

/// What the last pass reads but the picture itself.
struct Ending<'a> {
    ctx: &'a GpuContext,
    layouts: &'a Layouts,
    globals: &'a wgpu::Buffer,
    sampler: &'a wgpu::Sampler,
    eyes: &'a Eyes,
    bloom: &'a wgpu::TextureView,
    overlay: &'a wgpu::Texture,
    lookup: &'a wgpu::TextureView,
}

impl Ending<'_> {
    /// For a finished picture and how much of it has added up.
    fn of(&self, finished: &wgpu::TextureView, counts: &wgpu::TextureView) -> wgpu::BindGroup {
        use wgpu::BindingResource::{Sampler, TextureView};
        let what = [
            self.globals.as_entire_binding(),
            TextureView(finished),
            TextureView(self.bloom),
            TextureView(&self.overlay.create_view(&Default::default())),
            Sampler(self.sampler),
            self.eyes.state.as_entire_binding(),
            TextureView(&self.eyes.around),
            TextureView(self.lookup),
            TextureView(counts),
        ];
        let layout = &self.layouts.present;
        bind(&self.ctx.device, "present", layout, &what)
    }

    /// For what in it is bright enough to spread.
    fn bright(&self, finished: &wgpu::TextureView) -> wgpu::BindGroup {
        use wgpu::BindingResource::{Sampler, TextureView};
        let what = [
            TextureView(finished),
            Sampler(self.sampler),
            self.globals.as_entire_binding(),
            self.eyes.state.as_entire_binding(),
        ];
        bind(&self.ctx.device, "glare", &self.layouts.glare, &what)
    }
}

/// How many samples pictures have that may or may not stand alone.
fn sampling_of(quality: Quality, alone: bool) -> Sampling {
    match quality.smoothing {
        Smoothing::Temporal if !alone => Sampling::One,
        _ => Sampling::Four,
    }
}

impl SceneRenderer {
    /// How many samples the next picture has. Somebody who changes the smoothing gets it once all is
    /// compiled that draws with it, and pictures go on as before until then. One that has to be
    /// `alone` waits.
    fn ready_for(&mut self, wanted: Sampling, alone: bool) -> Sampling {
        let (tailor, asked) = &mut self.next;
        let now = self.pipelines.sampling();
        if now == wanted || self.pipelines.get().is_none() {
            *asked = None;
            return wanted;
        }
        if self.waits || alone {
            // It may be making just those.
            tailor.wait();
        }
        if self.waits || alone || *asked == Some(wanted) && !tailor.busy() {
            // What is missing by now is made with the picture.
            *asked = None;
            return wanted;
        }
        if tailor.busy() {
            return now;
        }
        let (device, layouts) = (&self.ctx.device, &self.layouts);
        let models = self.models.pipelines();
        let (light, format, without) = (self.light, self.format, models.without());
        let scene = {
            let (device, layouts) = (device.clone(), layouts.clone());
            let meshes = self.pipelines.get().is_some_and(|p| p.mesh.is_used());
            self.pipelines.job(wanted, move |sampling| {
                let made = Pipelines::new(&device, &layouts, light, format, sampling);
                if meshes {
                    do_all(made.mesh.jobs(without));
                }
                made
            })
        };
        let mut jobs: Vec<Task> = (self.grounds)
            .others(device, layouts, models, wanted)
            .chain(scene)
            .chain(self.particles.job(device, layouts, wanted))
            .chain(self.marks.other(device, layouts, wanted))
            .chain((self.waters).other((device, layouts), light, (wanted, without)))
            .collect();
        for name in models.others(wanted) {
            let (device, layouts) = (device.clone(), layouts.clone());
            let models = self.models.loader().pipelines().clone();
            jobs.push(Box::new(move || models.make(&device, &layouts, name)));
        }
        if jobs.is_empty() {
            return wanted;
        }
        let started = tailor.start(move || {
            threads::scope(|scope| {
                for job in jobs {
                    scope.spawn(job);
                }
            });
        });
        *asked = started.then_some(wanted);
        if started { now } else { wanted }
    }

    /// Has everything made and ready that draws with so many samples.
    fn set_sampling(&mut self, sampling: Sampling) {
        let (device, layouts) = (&self.ctx.device, &self.layouts);
        let (light, format) = (self.light, self.format);
        self.models.pipelines().set_sampling(sampling);
        self.models.set_follows(sampling == Sampling::One);
        self.pipelines.set(sampling);
        self.pipelines
            .need(|sampling| Pipelines::new(device, layouts, light, format, sampling));
        let pictures = self.models.pipelines();
        self.grounds
            .set_sampling(device, layouts, pictures, sampling);
        self.particles.set_sampling(sampling);
        self.marks.set_sampling(sampling);
    }

    fn frame_groups(
        &self,
        occlusion: &wgpu::TextureView,
        behind: &wgpu::TextureView,
        near: Near<'_>,
        surrounded: bool,
    ) -> [wgpu::BindGroup; 2] {
        [0, 1].map(|now| self.frame_group(occlusion, behind, near, now, surrounded))
    }

    /// What every shader of the scene pass reads, with one of the two sets of light nearby.
    fn frame_group(
        &self,
        occlusion: &wgpu::TextureView,
        behind: &wgpu::TextureView,
        (nearby, mirrors, mist, glances, above): Near<'_>,
        now: usize,
        surrounded: bool,
    ) -> wgpu::BindGroup {
        use wgpu::BindingResource::{Sampler, TextureView};
        let panorama = self.panorama.as_ref().filter(|_| surrounded);
        let around = panorama.unwrap_or(&self.painted.around);
        let [colors, details] = &self.decals.views();
        let nothing = &self.nothing;
        let [light, lean, part, open, names, shade] =
            nearby.map_or([nothing; 6], |near| near.views[now].each_ref());
        let occlusion = nearby.map_or(occlusion, |_| shade);
        let [nearest, seen] = mirrors.map_or([nothing; 2], |m| [&m.nearest, &m.seen]);
        bind(
            &self.ctx.device,
            "frame",
            &self.layouts.frame,
            &[
                self.globals.as_entire_binding(),
                Sampler(&self.clamped),
                Sampler(&self.tiled),
                Sampler(&self.shadow_cmp),
                TextureView(&self.shadow_all),
                TextureView(&self.noise),
                TextureView(&self.split_sum),
                TextureView(occlusion),
                TextureView(&around.mirror_view),
                TextureView(&around.matte_view),
                TextureView(behind),
                TextureView(&around.picture),
                self.lights[0].as_entire_binding(),
                self.lights[1].as_entire_binding(),
                self.lights[2].as_entire_binding(),
                self.decal_rows.as_entire_binding(),
                TextureView(colors),
                TextureView(details),
                TextureView(&self.bounce.views[0]),
                TextureView(&self.bounce.views[1]),
                TextureView(&self.bounce.views[2]),
                TextureView(light),
                TextureView(lean),
                TextureView(nearest),
                TextureView(seen),
                TextureView(mist.map_or(&self.mist.nothing, |cells| &cells.sum)),
                TextureView(&self.bounce.views[3]),
                TextureView(&self.clouds.views[0]),
                TextureView(&self.clouds.views[1]),
                TextureView(&self.cover.view),
                TextureView(&self.bounce.outlooks.views[0]),
                TextureView(&self.bounce.outlooks.views[1]),
                TextureView(part),
                TextureView(open),
                TextureView(names),
                TextureView(glances.map_or(&self.no_numbers, |all| &all.wishes)),
                TextureView(glances.map_or(nothing, |all| &all.light)),
                TextureView(above.map_or(nothing, |above| &above.view)),
            ],
        )
    }

    /// Room for a copy of the scene with softened levels, and the bindings that read it.
    fn create_behind(
        &self,
        targets: &Targets,
    ) -> (
        Option<(wgpu::Texture, wgpu::TextureView)>,
        [wgpu::BindGroup; 2],
    ) {
        use wgpu::TextureUsages as Usage;
        let (width, height) = targets.shown.inner;
        let copy = self.ctx.device.create_texture(&wgpu::TextureDescriptor {
            usage: Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING,
            ..texture(
                "scene behind",
                extent(width, height, 1),
                self.light,
                width.max(height).ilog2() + 1,
            )
        });
        let whole = copy.create_view(&Default::default());
        let first = copy.create_view(&wgpu::TextureViewDescriptor {
            mip_level_count: Some(1),
            ..Default::default()
        });
        let near = (
            targets.nearby.as_ref(),
            targets.mirrors.as_ref(),
            targets.mist.as_ref(),
            targets.glances.as_ref(),
            targets.above.as_ref(),
        );
        let groups = self.frame_groups(
            &targets.occlusion[1],
            &whole,
            near,
            targets.shown.surrounded,
        );
        (Some((copy, first)), groups)
    }
}

/// Places in the list of the parts that are wanted and in view.
fn seen_by<'a>(
    placed: &'a [Drawn],
    view: &'a View,
    wanted: impl Fn(&Drawn) -> bool + 'a,
) -> impl Iterator<Item = u32> + 'a {
    (0..)
        .zip(placed)
        .filter(move |(_, d)| wanted(d) && view.sees(d.center, d.radius))
        .map(|(at, _)| at)
}

/// Something that is blended over what is behind it.
enum Veil<'a> {
    World(&'a Item),
    Model(u32),
    Cloud(&'a Cloud),
}

/// Neighbours in depth that one of the pipelines can draw together.
struct VeilBatch<'a> {
    world: Vec<Batch>,
    models: Vec<ModelBatch>,
    cloud: Option<&'a Cloud>,
}

impl Loaded {
    fn items(&self, instance: &Instance) -> impl Iterator<Item = Item> {
        let t = instance.transform;
        let stretch = stretch(&t);
        let packed = pack_instance(instance);
        let glass = self.glass[instance.material as usize];
        let chunks = self.meshes[instance.mesh as usize].iter();
        chunks.map(move |&(shape, center, radius, half)| Item {
            shape,
            packed,
            center: std::array::from_fn(|r| {
                t[r][0] * center[0] + t[r][1] * center[1] + t[r][2] * center[2] + t[r][3]
            }),
            radius: radius * stretch,
            half: turned_box(&t, half),
            glass,
        })
    }
}

fn pack_instance(instance: &Instance) -> PackedInstance {
    PackedInstance {
        transform: instance.transform,
        // Eight bits are for the decals that it takes.
        material: instance.material | u32::from(instance.takes) << 24,
    }
}

/// Runs GPU work and turns anything the device rejects into an error.
pub(super) fn guarded<T>(ctx: &GpuContext, work: impl FnOnce() -> T) -> Result<T, GpuError> {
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
    let (_, radius) = sphere(vertices.iter().map(|v| v.position));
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

fn upload_world(ctx: &GpuContext, layouts: &Layouts, world: &World, grass: Vec<Meadow>) -> Loaded {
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
            let (center, radius) = sphere(used.clone());
            let shape = Shape::Mesh {
                first: indices.len() as u32,
                count: tris.len() as u32 * 3,
                base,
            };
            chunks.push((shape, center, radius, half_box(used, center)));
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
        traced: world
            .meshes
            .iter()
            .map(|mesh| bounce::Shape::of_mesh(mesh).map(Arc::new))
            .collect(),
        tones: world
            .materials
            .iter()
            .map(|m| tone_of(m, &world.textures))
            .collect(),
        placed: world.instances.clone(),
        grass,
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

/// Colour and glow of a material on the whole, or nothing for one that is seen through.
fn tone_of(material: &Material, textures: &[Texture]) -> Option<[Vec3; 2]> {
    let surface = &material.surface;
    let picture = surface.texture.and_then(|t| textures.get(t.index as usize));
    let picture = picture.map_or([1.0; 3], Texture::mean);
    let color = std::array::from_fn(|k| {
        let own = surface.base_color[k];
        let accent = surface.accent.map_or(own, |accent| accent[k]);
        0.5 * (own + accent) * picture[k]
    });
    // Only parts of it glow.
    let glows = if surface.emissive_below.is_some() {
        0.0
    } else {
        1.0
    };
    (material.opacity >= 1.0).then(|| [color, surface.emissive.map(|v| v * glows)])
}

/// Colour and detail arrays, one layer per texture.
fn texture_arrays(ctx: &GpuContext, textures: &[Texture]) -> [wgpu::TextureView; 2] {
    let size = textures.first().map_or(1, Texture::size) as u32;
    let mips = size.ilog2() + 1;
    let mut bytes = [Vec::new(), Vec::new()];
    // Mip chains are the slow part of a load, and every texture is independent.
    for chains in threads::each(textures.len(), |i| textures[i].mips()) {
        for (bytes, chain) in bytes.iter_mut().zip(chains) {
            bytes.extend(chain.iter().flat_map(|level| level.as_flattened()));
        }
    }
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

/// Share of even light that standing fibres send towards the eye, with the terms of model.wgsl.
fn fibre_share(n_dot_v: f32, roughness: f32) -> f32 {
    const TALL: u32 = 32;
    const ROUND: u32 = 24;
    let inv = 1.0 / (roughness * roughness).max(0.005);
    let v = [(1.0 - n_dot_v * n_dot_v).max(0.0).sqrt(), 0.0, n_dot_v];
    let mut sum = 0.0;
    for i in 0..TALL {
        // Most of it comes at grazing angles, so samples crowd there.
        let t = (i as f32 + 0.5) / TALL as f32;
        let z = t * t;
        let flat = (1.0 - z * z).sqrt();
        for j in 0..ROUND {
            let (s, c) = ((j as f32 + 0.5) / ROUND as f32 * std::f32::consts::PI).sin_cos();
            let h = unit([flat * c + v[0], flat * s, z + v[2]], [0.0, 0.0, 1.0]);
            let sin2 = (1.0 - h[2] * h[2]).max(0.007_812_5);
            let d = (2.0 + inv) * sin2.powf(inv * 0.5);
            sum += d / (4.0 * (z + n_dot_v - z * n_dot_v)) * z * 2.0 * t;
        }
    }
    (sum / (TALL * ROUND) as f32).min(1.0)
}

/// For each roughness across and cosine of the view down: scale and bias on F0 for light from
/// everywhere (Karis 2013), and what the fibres of cloth reflect. The first two are the same 32 by
/// 32 table with 64 samples per entry as `domains/render/render/src/ibl.rs`.
fn split_sum_table() -> Vec<[u16; 4]> {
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
            table.push([
                half(scale / SAMPLES as f32),
                half(bias / SAMPLES as f32),
                half(fibre_share(n_dot_v, roughness)),
                0,
            ]);
        }
    }
    table
}

fn pack_globals(
    frame: &Frame,
    view: &View,
    sun: Vec3,
    maps: &[Cascade; CASCADES],
    cells: Vec4,
    volume: &[Vec4; 2],
    size: (u32, u32),
) -> Globals {
    let with = |[x, y, z]: Vec3, w: f32| [x, y, z, w];
    let shown = |color: Vec3, w: f32| with(color.map(|c| c.max(0.0).powf(1.0 / 2.2)), w);
    let env = &frame.environment;
    let (sky, fog) = (&env.sky, &env.fog);
    let post = &match frame.display {
        Display::Lit => env.post,
        // Colours come out as they went in.
        Display::Flat | Display::Wire => super::Post {
            exposure: 1.0,
            white: 6500.0,
            tone: super::Tone::Neutral,
            bloom: 0.0,
            saturation: 1.0,
            contrast: 1.0,
            vignette: 0.0,
            occlusion: 0.0,
            adapt: None,
            even: [0.0; 2],
            focus: None,
            shutter: 0.0,
            grade: Grade::default(),
            grain: 0.0,
            fringe: 0.0,
        },
    };
    let [tan_x, tan_y] = view.tan;

    // Reversed infinite depth, or reversed even depth for a parallel view.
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
    if view.parallel {
        let scale = 0.5 / PARALLEL_REACH_M;
        for k in 0..3 {
            view_proj[k * 4 + 2] = -view.forward[k] * scale;
            view_proj[k * 4 + 3] = 0.0;
        }
        view_proj[14] = 0.5 + dot(view.eye, view.forward) * scale;
        view_proj[15] = 1.0;
    }

    let clouds = sky.clouds.unwrap_or(super::Clouds {
        color: [0.0; 3],
        cover: 0.0,
        layer: None,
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
        tint: [
            sky.tint.clamp(0.0, 1.0),
            match post.tone {
                super::Tone::Neutral => 0.0,
                super::Tone::Film => 1.0,
                super::Tone::Natural => 2.0,
            },
            0.0,
            0.0,
        ],
        fog: [
            fog.start,
            1.0 / fog.range.max(1e-3),
            fog.limit.clamp(0.0, 1.0),
            fog.falloff.max(0.0),
        ],
        air: [fog.floor, env.wind[0], env.wind[1], 0.0],
        volume_origin: volume[0],
        volume_size: volume[1],
        post: [
            post.exposure,
            post.bloom.clamp(0.0, 1.0),
            post.saturation,
            post.contrast,
        ],
        finish: [post.vignette, post.occlusion.clamp(0.0, 1.0), 0.0, 0.0],
        lens: [
            f32::from(u8::from(view.parallel)),
            view.looks_away(view.eye),
            PARALLEL_REACH_M,
            f32::from(u8::from(frame.display != Display::Lit)),
        ],
        surround: sky.panorama.map_or([1.0, 0.0, 1.0, 0.0], |p| {
            let (sin, cos) = p.turn.sin_cos();
            [cos, sin, p.strength, 1.0]
        }),
        cells,
        decals: [0.0; 4],
        probes: [[0.0; 4]; 3],
        bounced: [0.0; 4],
        before: [0.0; 16],
        shift: [0.0; 4],
        past: [frame.time, 1.0, 0.0, 0.0],
        mirrors: [0.0; 4],
        mist: [0.0; 4],
        eyes: [
            f32::from(u8::from(post.adapt.is_some())),
            post.even[0].clamp(0.0, 1.0),
            post.even[1].clamp(0.0, 1.0),
            0.0,
        ],
        clouds: [[0.0; 4]; 5],
        grade: grade::packed(&post.grade, post.white, (post.grain, post.fringe)),
        outlooks: [[0.0; 4]; 2],
        moon: [[0.0; 4]; 5],
    }
}

/// The sun, and the moon if there is one, with their light above the air.
#[derive(Clone, Copy, Debug)]
struct Suns {
    sun: Sun,
    moon: Option<Sun>,
    /// The moon lights the ground, as the sun has set.
    moonlit: bool,
}

impl Suns {
    fn of(environment: &Environment) -> Self {
        let turned = |sun: Sun| Sun {
            direction: unit(sun.direction, [0.0, 1.0, 0.0]),
            ..sun
        };
        let (sun, sky) = (environment.sun, &environment.sky);
        let air = sky.air.filter(|_| sky.panorama.is_none());
        let moon = sky.moon.filter(|_| air.is_some());
        let mut suns = Self {
            sun: turned(sun),
            moon: moon.map(|moon| {
                turned(Sun {
                    direction: moon.direction,
                    color: moon.light(sun.direction),
                    size: moon.size,
                    ..sun
                })
            }),
            moonlit: false,
        };
        if let Some(air) = air {
            suns.moonlit = suns.shining(&air, air.height * 1e-3).1;
        }
        suns
    }

    /// The one that shines at this height in kilometres, with what of its light gets there, and if it is the moon.
    fn shining(&self, air: &Air, height_km: f32) -> (Sun, bool) {
        let there = |sun: Sun| {
            let part = air.sunlight(height_km, sun.direction[1], sun.size);
            Sun {
                color: std::array::from_fn(|k| sun.color[k] * part[k]),
                ..sun
            }
        };
        let sun = there(self.sun);
        let Some(moon) = self.moon else {
            return (sun, false);
        };
        if sun.color.iter().any(|c| *c > 0.0) {
            return (sun, false);
        }
        // Its light comes while the sky gets darker by far more, so that nobody sees when shadows turn from the one to
        // the other. Without a sun there is nothing to wait for.
        let set = Air::set(height_km, self.sun.direction[1], self.sun.size);
        let part = if self.sun.color.iter().any(|c| *c > 0.0) {
            let t = (set / 1.5_f32.to_radians()).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        } else {
            1.0
        };
        let moon = there(moon);
        let color = moon.color.map(|c| c * part);
        (Sun { color, ..moon }, true)
    }

    /// The one whose light falls on the ground.
    fn first(&self) -> Sun {
        self.moon.filter(|_| self.moonlit).unwrap_or(self.sun)
    }

    /// The other of the two, if there are two.
    fn second(&self) -> Option<Sun> {
        self.moon
            .map(|moon| if self.moonlit { self.sun } else { moon })
    }
}

/// The clouds with depth of a picture, if it has any.
fn weather(frame: &Frame, suns: &Suns) -> Option<Weather> {
    let sky = &frame.environment.sky;
    let (air, clouds) = (sky.air?, sky.clouds?);
    let layer = clouds.layer?;
    if sky.panorama.is_some() || clouds.cover.max(layer.ice) <= 0.0 {
        return None;
    }
    let middle = air.height + layer.from + 0.5 * layer.high;
    let (sun, _) = suns.shining(&air, middle * 1e-3);
    let [air, dust] = air.parts();
    Some(Weather {
        layer,
        cover: clouds.cover.min(1.0),
        sun: sun.direction,
        light: sun.color,
        air,
        dust,
    })
}

/// Has the shaders take the sky from its tables.
fn compute_sky(globals: &mut Globals, air: &Air, environment: &Environment, suns: &Suns) {
    /// Light does not get brighter than this in the picture, so that the bloom of the sun stays in bounds.
    const DISC: f32 = 400.0;
    /// Kilometres. There it still shines on clouds when it has set on the ground.
    const CLOUDS: f32 = 3.0;
    /// How much of its light the face of the moon sends back.
    const FACE: f32 = 0.12 / std::f32::consts::PI;
    let sun = &environment.sun;
    let size = sun.size.clamp(1e-3, 0.2);
    let [x, y, z] = suns.first().color;
    globals.glow = [x, y, z, air.stars.max(0.0)];
    globals.tint[3] = 1.0;
    let [x, y, z] = air.land;
    globals.below = [x, y, z, air.dip()];
    let [x, y, z] = air.thickness();
    globals.haze = [x, y, z, size];
    let seen = |toward: Vec3, size: f32| {
        air.sunlight(air.height * 1e-3, unit(toward, [0.0, 1.0, 0.0])[1], size)
    };
    let with = |v: Vec3, w: f32| [v[0], v[1], v[2], w];
    if environment.sky.disc > 0.0 {
        let round = std::f32::consts::PI * size * size;
        let disc = (1.0 / round).min(DISC);
        let part = seen(sun.direction, size);
        globals.moon[4] = std::array::from_fn(|k| match k {
            3 => 0.0,
            _ => sun.color[k] * part[k] * disc,
        });
    }
    if let (Some(moon), Some(second)) = (&environment.sky.moon, suns.second()) {
        let size = moon.size.clamp(1e-3, 0.2);
        let part = seen(moon.direction, size);
        let face = std::array::from_fn(|k| sun.color[k] * part[k] * FACE * moon.face.max(0.0));
        let full = f32::from(u8::from(moon.full));
        globals.moon[0] = with(unit(moon.direction, [0.0, 1.0, 0.0]), size);
        globals.moon[1] = with(face, full);
        globals.moon[2] = with(second.direction, 1.0);
        globals.moon[3] = with(second.color, 0.0);
        globals.moon[4][3] = f32::from(u8::from(suns.moonlit));
    }
    let up_there = suns.shining(air, CLOUDS).0.color;
    let color: Vec3 = up_there.map(|c| (0.2 * c).max(0.0).powf(1.0 / 2.2));
    globals.cloud[..3].copy_from_slice(&color);
}

// ---- Descriptors --------------------------------------------------------------------------------

pub(super) const fn extent(width: u32, height: u32, depth_or_array_layers: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers,
    }
}

pub(super) const fn texture(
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

pub(super) fn color_target(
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

pub(super) fn depth_target(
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

pub(super) fn bind(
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
        for [scale, bias, ..] in &table {
            assert!(value(*scale) + value(*bias) < 1.01);
        }
        // A smooth surface seen head on reflects exactly F0.
        let [scale, bias, ..] = table[31 * 32].map(value);
        assert!((scale - 1.0).abs() < 0.01 && bias < 0.01, "{scale} {bias}");
        // Fully rough and head on, D is 1/pi and visibility 0.5 / (1 + N.L), which integrates to
        // 1 - ln 2.
        let [scale, bias, ..] = table[31 * 32 + 31].map(value);
        let exact = 1.0 - std::f32::consts::LN_2;
        assert!((scale + bias - exact).abs() < 0.01, "{scale} {bias}");
        assert!(bias < 0.01, "{bias}");
        // Fibres, against an integral with 160 000 samples.
        for (n_dot_v, roughness, exact) in [(0.9, 0.8, 0.134), (0.5, 0.5, 0.230), (0.2, 1.0, 0.422)]
        {
            let share = fibre_share(n_dot_v, roughness);
            assert!((share - exact).abs() < 0.01, "{share} not {exact}");
        }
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
            half: [1.0; 3],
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
            half: [1.0; 3],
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
                // The number of the material, and above it that it takes all decals.
                assert_eq!(stream[i as usize].material, first | 0xff << 24);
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

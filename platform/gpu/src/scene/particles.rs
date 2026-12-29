//! Particles and trails: which are drawn, and in what order.
use super::decoded::PictureFile;
use super::light::View;
use super::loading::{Changing, ModelLoader};
use super::marks::covered;
use super::pipelines::{DEPTH, Each, Layouts, PuffPipelines, Sampling, Task, VEIL};
use super::renderer::{Stream, bind, color_target, extent, texture};
use super::{Blend, Facing, Particle, ParticleBatch, ParticleLook, RibbonBatch, Vec3, dot, sub};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, bytes_of, cast_slice};
use picture_blocks::Kind;
use std::ops::Range;
use wgpu::util::DeviceExt;

/// A picture for particles on the graphics card. Stays valid until it is removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PictureId {
    slot: u32,
    turn: u32,
}

struct Slot {
    turn: u32,
    picture: Option<(Changing, [u32; 2])>,
}

/// `Puffs` in puffs.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Packed {
    shape: [f32; 4],
    light: [f32; 4],
    start: [u32; 4],
    texels: [f32; 4],
}

/// Whether a stretch of a trail goes on at its start and at its end.
const HAS_BEFORE: u32 = 1 << 30;
const HAS_AFTER: u32 = 1 << 31;

/// Particles that are about this wide in the picture, in pixels, are drawn at half its size. They
/// have nothing fine to lose, and cover many pixels many times.
const LARGE_PX: f32 = 96.0;

/// How often the layers can take turns in a frame. The rest, which is farther away, is drawn at
/// full size.
const TURNS: usize = 8;

/// Where particles add up before they go over the scene.
pub(super) struct Layer {
    color: wgpu::TextureView,
    /// Of the scene, with one sample.
    depth: wgpu::TextureView,
    /// All of its pixels.
    whole: [u32; 4],
    /// What the depth comes from.
    lower: wgpu::BindGroup,
    over: wgpu::BindGroup,
    /// The same with the samples of the scene.
    resolve: wgpu::BindGroup,
}

impl Layer {
    fn new(
        device: &wgpu::Device,
        layouts: &Layouts,
        scene: &Scene,
        half: bool,
        sampling: Sampling,
    ) -> Self {
        let which = sampling as usize;
        let (width, height) = scene.size;
        let size = if half {
            extent(width.div_ceil(2), height.div_ceil(2), 1)
        } else {
            extent(width, height, 1)
        };
        let [color, depth] = [VEIL, DEPTH].map(|format| {
            let made = device.create_texture(&wgpu::TextureDescriptor {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                ..texture("particle layer", size, format, 1)
            });
            made.create_view(&Default::default())
        });
        use wgpu::BindingResource::TextureView;
        let globals = scene.globals.as_entire_binding();
        let all = [
            globals.clone(),
            TextureView(&color),
            TextureView(&depth),
            TextureView(scene.depth),
            TextureView(scene.color),
            scene.eyes.as_entire_binding(),
        ];
        let from = [globals, TextureView(scene.depth)];
        Self {
            whole: [0, 0, size.width, size.height],
            lower: bind(device, "layer depth", &layouts.distance[which], &from),
            over: bind(device, "veil", &layouts.veil[which], &all[..4]),
            resolve: bind(device, "veiled", &layouts.veiled[which], &all),
            color,
            depth,
        }
    }

    fn against(&self, clear: Option<f32>) -> wgpu::RenderPassDepthStencilAttachment<'_> {
        wgpu::RenderPassDepthStencilAttachment {
            view: &self.depth,
            depth_ops: clear.map(|depth| wgpu::Operations {
                load: wgpu::LoadOp::Clear(depth),
                store: wgpu::StoreOp::Store,
            }),
            stencil_ops: None,
        }
    }
}

/// What particles are drawn against. Color and depth have several samples.
pub(super) struct Scene<'a> {
    pub view: &'a View,
    pub size: (u32, u32),
    pub globals: &'a wgpu::Buffer,
    /// How far exposure has come, see [`super::eyes::Eyes`].
    pub eyes: &'a wgpu::Buffer,
    pub color: &'a wgpu::TextureView,
    pub depth: &'a wgpu::TextureView,
    pub nothing: &'a wgpu::TextureView,
}

/// Left, top, width and height of the pixels that hold all of these.
fn area<'a>(clouds: impl Iterator<Item = &'a Cloud> + Clone) -> [u32; 4] {
    let all = clouds.map(|c| c.area);
    let from = [0, 1].map(|k| all.clone().map(|a| a[k]).min().unwrap_or(0));
    let to = [0, 1].map(|k| all.clone().map(|a| a[k] + a[k + 2]).max().unwrap_or(0));
    [from[0], from[1], to[0] - from[0], to[1] - from[1]]
}

/// A part of the picture and what is drawn in it.
#[derive(Clone, Debug, PartialEq)]
struct Tile {
    /// Left, top, width and height in pixels of the layer. `None` for all of it.
    pixels: Option<[u32; 4]>,
    instances: Range<u32>,
}

/// Everything of one look, ready to draw.
pub(super) struct Cloud {
    /// Distance along the view.
    pub depth: f32,
    /// Whether it goes to the layer of half size.
    pub half: bool,
    /// Pixels that hold all of it: left, top, width and height.
    area: [u32; 4],
    ribbon: bool,
    tiles: Vec<Tile>,
    group: wgpu::BindGroup,
}

/// What a batch adds to a frame.
struct Part<'a> {
    /// Its particles or points as they are.
    bytes: &'a [u8],
    look: ParticleLook,
    /// Its share of the order in which things are drawn.
    order: Range<usize>,
    depth: f32,
    half: bool,
    area: [u32; 4],
    ribbon: bool,
    tiles: Vec<Tile>,
}

pub(super) struct Particles {
    slots: Vec<Slot>,
    /// Made with the first particle.
    pipelines: Each<PuffPipelines>,
    light: wgpu::TextureFormat,
    points: Stream,
    order: Stream,
    sorter: Sorter,
    tiler: Tiler,
}

impl Particles {
    pub(super) fn new(light: wgpu::TextureFormat) -> Self {
        Self {
            slots: Vec::new(),
            pipelines: Each::default(),
            light,
            points: Stream::new("particles"),
            order: Stream::new("particle order"),
            sorter: Sorter::new(),
            tiler: Tiler::new(),
        }
    }

    pub(super) const fn set_sampling(&mut self, sampling: Sampling) {
        self.pipelines.set(sampling);
    }

    /// Makes the pipelines for `sampling`, if there are pictures for particles. The first puff of smoke
    /// would otherwise wait for them.
    pub(super) fn job(
        &self,
        device: &wgpu::Device,
        layouts: &Layouts,
        sampling: Sampling,
    ) -> Option<Task> {
        let used = self.slots.iter().any(|slot| slot.picture.is_some());
        let (device, layouts, light) = (device.clone(), layouts.clone(), self.light);
        let make = move |sampling| PuffPipelines::new(&device, &layouts, light, sampling);
        used.then(|| self.pipelines.job(sampling, make)).flatten()
    }

    fn picture(&self, id: PictureId) -> Option<&(Changing, [u32; 2])> {
        let slot = self.slots.get(id.slot as usize)?;
        slot.picture.as_ref().filter(|_| slot.turn == id.turn)
    }

    pub(super) fn add(
        &mut self,
        loader: &ModelLoader,
        picture: &PictureFile,
    ) -> Result<PictureId, String> {
        let size = picture.size().into();
        let shown = loader.file_now(picture, Kind::Color)?;
        let free = self.slots.iter().position(|s| s.picture.is_none());
        let slot = free.unwrap_or_else(|| {
            self.slots.push(Slot {
                turn: 0,
                picture: None,
            });
            self.slots.len() - 1
        });
        self.slots[slot].picture = Some((shown, size));
        Ok(PictureId {
            slot: slot as u32,
            turn: self.slots[slot].turn,
        })
    }

    pub(super) fn remove(&mut self, id: PictureId) {
        if self.picture(id).is_some() {
            let slot = &mut self.slots[id.slot as usize];
            slot.picture = None;
            slot.turn += 1;
        }
    }

    pub(super) fn check(&self, look: &ParticleLook) -> Result<(), String> {
        if look.grid.contains(&0) {
            return Err(format!("a flipbook of {:?} pictures", look.grid));
        }
        match look.picture {
            Some(id) if self.picture(id).is_none() => Err(format!("{id:?} has been removed")),
            _ => Ok(()),
        }
    }

    /// Sorts and uploads what is in view.
    pub(super) fn gather(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        scene: &Scene,
        layers: &mut [Option<Layer>; 2],
        particles: &[ParticleBatch],
        ribbons: &[RibbonBatch],
    ) -> Vec<Cloud> {
        let view = scene.view;
        let along = |p: Vec3| dot(sub(p, view.eye), view.forward);
        let seen = |ball: (Vec3, f32), count: usize| {
            let area = covered(view, scene.size, 4.0, std::iter::once(ball));
            area.filter(|_| count > 0)
        };
        let pixels = 0.5 * scene.size.1 as f32 / view.tan[1];
        let project = Projection::new(view, scene.size);
        let mut parts: Vec<Part> = Vec::new();
        let mut order = Vec::new();
        for batch in particles {
            if seen(batch.bounds, batch.particles.len()).is_none() {
                continue;
            }
            let from = order.len();
            // Behind the eye there is nothing to draw.
            let (mut covers, mut wide) = (0.0_f32, 0.0_f32);
            self.tiler.spots.clear();
            let spots = &mut self.tiler.spots;
            let depths = (0..).zip(batch.particles).filter_map(|(i, p)| {
                let z = along(p.position);
                let shown = z.is_finite() && (view.parallel || z > 0.0) && p.size > 0.0;
                spots.push(if shown {
                    project.spot(p, z, batch.look.facing)
                } else {
                    Spot::default()
                });
                if !shown {
                    return None;
                }
                let across = pixels * p.size / if view.parallel { 1.0 } else { z.max(p.size) };
                covers += across * across;
                wide += across * across * across;
                Some((z, i))
            });
            // Light adds up the same in any order.
            let adds = batch.look.blend == Blend::Add;
            if adds {
                order.extend(depths.map(|(_, i)| i));
            } else {
                self.sorter.back_to_front(depths, &mut order);
            }
            let Some(area) = held(&self.tiler.spots, scene.size) else {
                order.truncate(from);
                continue;
            };
            // The width at the average pixel that they cover.
            let width = wide / covers.max(f32::MIN_POSITIVE);
            let half = width > LARGE_PX;
            let tiles = self
                .tiler
                .split(&mut order, from, scene.size, (width, half, adds));
            let bytes = cast_slice(batch.particles);
            let depth = along(batch.bounds.0);
            parts.push(Part {
                bytes,
                look: batch.look,
                order: from..order.len(),
                depth,
                half,
                area,
                ribbon: false,
                tiles,
            });
        }
        for batch in ribbons {
            let Some(area) = seen(batch.bounds, batch.points.len()) else {
                continue;
            };
            let from = order.len();
            let pieces = batch.strips.iter().flat_map(|strip| {
                let last = strip.end.min(batch.points.len() as u32);
                (strip.start..last.saturating_sub(1)).map(move |i| {
                    let before = if i > strip.start { HAS_BEFORE } else { 0 };
                    let after = if i + 2 < last { HAS_AFTER } else { 0 };
                    (i, before | after)
                })
            });
            let depths = pieces.filter_map(|(i, ends)| {
                let [a, b] = [i, i + 1].map(|i| along(batch.points[i as usize].position));
                let z = 0.5 * (a + b);
                (z.is_finite() && (view.parallel || a.max(b) > 0.0)).then_some((z, i | ends))
            });
            self.sorter.back_to_front(depths, &mut order);
            let bytes = cast_slice(batch.points);
            let depth = along(batch.bounds.0);
            parts.push(Part {
                bytes,
                look: batch.look,
                order: from..order.len(),
                depth,
                half: false,
                area,
                ribbon: true,
                tiles: vec![Tile {
                    pixels: None,
                    instances: 0..(order.len() - from) as u32,
                }],
            });
        }
        parts.retain(|part| !part.order.is_empty());
        parts.sort_by(|a, b| b.depth.total_cmp(&a.depth));
        let mut turns = 0;
        let mut last = None;
        for part in parts.iter_mut().rev() {
            // Tiles are in pixels of the layer.
            if part.half && turns >= TURNS {
                part.half = false;
                let size = scene.size;
                for pixels in part.tiles.iter_mut().filter_map(|t| t.pixels.as_mut()) {
                    let [x, y, width, height] = pixels.map(|v| v * 2);
                    *pixels = [x, y, width.min(size.0 - x), height.min(size.1 - y)];
                }
            }
            turns += usize::from(last.replace(part.half) != Some(part.half));
        }
        if parts.is_empty() {
            return Vec::new();
        }
        let (device, light) = (&ctx.device, self.light);
        self.pipelines
            .need(|sampling| PuffPipelines::new(device, layouts, light, sampling));
        let sources: Vec<&[u8]> = parts.iter().map(|part| part.bytes).collect();
        self.points.write_parts(ctx, &sources);
        self.order.write(ctx, &order);
        let (Some(points), Some(order)) = (&self.points.buffer, &self.order.buffer) else {
            return Vec::new();
        };
        let mut first = 0;
        let mut out = Vec::new();
        let sampling = self.pipelines.sampling();
        for part in parts {
            let picture = part.look.picture.and_then(|id| self.picture(id));
            let packed = pack(&part, picture.map(|p| p.1), first);
            first += part.bytes.len() as u32 / 4;
            let data = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("particle look"),
                contents: bytes_of(&packed),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let layer = layers[usize::from(part.half)]
                .get_or_insert_with(|| Layer::new(device, layouts, scene, part.half, sampling));
            use wgpu::BindingResource::TextureView;
            let shown = picture.and_then(|p| p.0.view());
            let group = bind(
                device,
                "particles",
                &layouts.puffs,
                &[
                    data.as_entire_binding(),
                    points.as_entire_binding(),
                    order.as_entire_binding(),
                    TextureView(shown.as_ref().unwrap_or(scene.nothing)),
                    TextureView(&layer.depth),
                ],
            );
            out.push(Cloud {
                depth: part.depth,
                half: part.half,
                area: part.area,
                ribbon: part.ribbon,
                tiles: part.tiles,
                group,
            });
        }
        out
    }

    /// Gives the layers that are in use the depth of the scene.
    pub(super) fn prepare(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        layers: &[Option<Layer>; 2],
        clouds: &[Cloud],
    ) {
        for (half, layer) in layers.iter().enumerate() {
            let on = clouds.iter().filter(|c| usize::from(c.half) == half);
            let (Some(layer), Some(pipelines), true) =
                (layer, self.pipelines.get(), on.clone().next().is_some())
            else {
                continue;
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("layer depth"),
                depth_stencil_attachment: Some(layer.against(Some(0.0))),
                ..Default::default()
            });
            let [x, y, width, height] = area(on);
            let [right, bottom] = [x + width, y + height].map(|v| v.div_ceil(1 << half));
            let [x, y] = [x, y].map(|v| v >> half);
            pass.set_scissor_rect(x, y, right - x, bottom - y);
            pass.set_pipeline(&pipelines.depths[half]);
            pass.set_bind_group(0, &layer.lower, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    /// Draws neighbours in depth into a layer. `world` is the frame and the world.
    pub(super) fn fill(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        layer: &Layer,
        world: [&wgpu::BindGroup; 2],
        clouds: &[&Cloud],
        timestamp_writes: Option<wgpu::RenderPassTimestampWrites>,
    ) {
        let clear = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("particles"),
            color_attachments: &[Some(color_target(&layer.color, clear))],
            depth_stencil_attachment: Some(layer.against(None)),
            timestamp_writes,
            ..Default::default()
        });
        for (i, group) in (0..).zip(world) {
            pass.set_bind_group(i, group, &[]);
        }
        let Some(pipelines) = self.pipelines.get() else {
            return;
        };
        for cloud in clouds {
            pass.set_pipeline(if cloud.ribbon {
                &pipelines.ribbons
            } else {
                &pipelines.particles
            });
            pass.set_bind_group(2, &cloud.group, &[]);
            for tile in &cloud.tiles {
                let [x, y, width, height] = tile.pixels.unwrap_or(layer.whole);
                pass.set_scissor_rect(x, y, width, height);
                pass.draw(0..4, tile.instances.clone());
            }
        }
    }

    /// Lays a filled layer over the scene. Changes bind group 0 and the scissors.
    pub(super) fn lay(&self, pass: &mut wgpu::RenderPass, layer: &Layer, clouds: &[&Cloud]) {
        if let (Some(pipelines), Some(first)) = (self.pipelines.get(), clouds.first()) {
            let [x, y, width, height] = area(clouds.iter().copied());
            pass.set_scissor_rect(x, y, width, height);
            pass.set_bind_group(0, &layer.over, &[]);
            // With one sample for each pixel none of them is at an edge.
            let count = match self.pipelines.sampling() {
                Sampling::Four => 2,
                Sampling::One => 1,
            };
            for pipeline in &pipelines.veils[usize::from(first.half)][..count] {
                pass.set_pipeline(pipeline);
                pass.draw(0..3, 0..1);
            }
        }
    }

    /// Resolves the part of the scene that a filled layer covers, together with the layer.
    pub(super) fn resolve(&self, pass: &mut wgpu::RenderPass, layer: &Layer, clouds: &[&Cloud]) {
        if let (Some(pipelines), Some(first)) = (self.pipelines.get(), clouds.first()) {
            let [x, y, width, height] = area(clouds.iter().copied());
            pass.set_scissor_rect(x, y, width, height);
            pass.set_bind_group(0, &layer.resolve, &[]);
            pass.set_pipeline(&pipelines.veiled[usize::from(first.half)]);
            pass.draw(0..3, 0..1);
        }
    }
}

/// `first` is where its numbers start among all of them.
fn pack(part: &Part, picture: Option<[u32; 2]>, first: u32) -> Packed {
    let look = &part.look;
    // A trail runs along its whole picture.
    let grid = if part.ribbon { [1; 2] } else { look.grid };
    let grid = grid.map(f32::from);
    let [w, h] = picture.unwrap_or([1; 2]);
    let cell = [w as f32 / grid[0], h as f32 / grid[1]];
    let (facing, stretch) = match look.facing {
        Facing::Camera => (0, 0.0),
        Facing::Upright => (1, 0.0),
        Facing::Velocity { stretch } => (2, stretch.max(0.0)),
        Facing::Flat => (3, 0.0),
    };
    let on = |v: bool| f32::from(u8::from(v));
    Packed {
        shape: [grid[0], grid[1], stretch, on(picture.is_some())],
        light: [
            look.lit.clamp(0.0, 1.0),
            look.soft.max(0.0),
            on(look.blend == Blend::Add),
            on(look.blend == Blend::Premultiplied),
        ],
        start: [first, facing, part.order.start as u32, u32::from(part.half)],
        // Below four texels neighbours in the flipbook would run into each other.
        texels: [
            cell[0],
            cell[1],
            (cell[0].min(cell[1]) / 4.0).max(1.0).log2().floor(),
            0.0,
        ],
    }
}

/// Where a particle is in the picture: its middle and how far it reaches, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Spot {
    at: [f32; 2],
    reach: f32,
}

/// Pixels that hold all of them: left, top, width and height. `None` when they are out of view.
fn held(spots: &[Spot], (width, height): (u32, u32)) -> Option<[u32; 4]> {
    let (mut low, mut high) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
    for spot in spots.iter().filter(|spot| spot.reach > 0.0) {
        for k in 0..2 {
            low[k] = low[k].min(spot.at[k] - spot.reach);
            high[k] = high[k].max(spot.at[k] + spot.reach);
        }
    }
    // Room for the texels of the smaller layer.
    let size = [width, height];
    let from = [0, 1].map(|k| (low[k] - 4.0).clamp(0.0, size[k] as f32) as u32);
    let to = [0, 1].map(|k| (high[k] + 4.0).clamp(0.0, size[k] as f32) as u32);
    (from[0] < to[0] && from[1] < to[1])
        .then(|| [from[0], from[1], to[0] - from[0], to[1] - from[1]])
}

struct Projection<'a> {
    view: &'a View,
    /// Half the size of the picture, and pixels per metre at one metre.
    middle: [f32; 2],
    scale: [f32; 2],
}

impl<'a> Projection<'a> {
    fn new(view: &'a View, (width, height): (u32, u32)) -> Self {
        let middle = [width, height].map(|v| v as f32 * 0.5);
        Self {
            view,
            middle,
            scale: [middle[0] / view.tan[0], -middle[1] / view.tan[1]],
        }
    }

    /// Holds all of a particle at a distance along the view, however it is turned.
    fn spot(&self, p: &Particle, away: f32, facing: Facing) -> Spot {
        let rel = sub(p.position, self.view.eye);
        let [x, y] = [self.view.right, self.view.up].map(|axis| dot(rel, axis));
        let mut tall = p.size * p.aspect.abs();
        if let Facing::Velocity { stretch } = facing {
            tall += dot(p.velocity, p.velocity).sqrt() * stretch.max(0.0);
        }
        let radius = 0.5 * (p.size * p.size + tall * tall).sqrt();
        if self.view.parallel {
            return Spot {
                at: [
                    self.middle[0] + x * self.scale[0],
                    self.middle[1] + y * self.scale[1],
                ],
                reach: radius * self.scale[0],
            };
        }
        // What faces the camera is as far away everywhere. The rest can lean towards the eye, and
        // looks larger and farther from the middle of the picture there.
        let near = match facing {
            Facing::Camera => away,
            _ => (away - radius).max(self.view.near),
        };
        let lean = (1.0 / near - 1.0 / away) * (x * x + y * y).sqrt();
        Spot {
            at: [
                self.middle[0] + x / away * self.scale[0],
                self.middle[1] + y / away * self.scale[1],
            ],
            reach: (radius / near + lean) * self.scale[0],
        }
    }
}

/// Puts particles that are next to each other in the picture next to each other in the order. A
/// graphics card spends several times as long on small ones that jump about.
struct Tiler {
    /// For each particle of a batch.
    spots: Vec<Spot>,
    /// The first and last column, and the first and last row of the tiles that it reaches into.
    spans: Vec<[u8; 4]>,
    sorted: Vec<u32>,
    starts: Vec<u32>,
}

/// A span without tiles.
const NOWHERE: [u8; 4] = [1, 0, 1, 0];

/// The tiles in a span, of a grid with that many columns.
fn reached([left, right, top, bottom]: [u8; 4], columns: u32) -> impl Iterator<Item = usize> {
    (top..=bottom).flat_map(move |y| {
        (left..=right).map(move |x| usize::from(y) * columns as usize + usize::from(x))
    })
}

/// Fewer particles than this stay as they are.
const TILED: usize = 1024;

impl Tiler {
    const fn new() -> Self {
        Self {
            spots: Vec::new(),
            spans: Vec::new(),
            sorted: Vec::new(),
            starts: Vec::new(),
        }
    }

    /// Splits `order` from `from` on into tiles of the picture. Each holds all that reaches into it
    /// in the order it had, and is drawn without touching its neighbours, so the picture stays the
    /// same. Where the order does not matter, each particle goes to one tile, and all are drawn at
    /// once.
    fn split(
        &mut self,
        order: &mut Vec<u32>,
        from: usize,
        size: (u32, u32),
        (width, half, any_order): (f32, bool, bool),
    ) -> Vec<Tile> {
        let count = order.len() - from;
        let whole = |count: usize| {
            vec![Tile {
                pixels: None,
                instances: 0..count as u32,
            }]
        };
        // Few of them reach over the border of a tile that is much larger than they are.
        let side = (width * 4.0).clamp(64.0, 4096.0) as u32;
        let side = side.next_power_of_two();
        let grid = [size.0.div_ceil(side), size.1.div_ceil(side)];
        if count < TILED || grid[0] * grid[1] < 4 || grid.iter().any(|n| *n > 256) {
            return whole(count);
        }
        // Room for a texel of the smaller layer.
        let room = if half { 2.0 } else { 1.0 };
        let (scale, last) = (1.0 / side as f32, grid.map(|n| n as f32 - 1.0));
        self.spans.clear();
        self.starts.clear();
        self.starts.resize((grid[0] * grid[1]) as usize + 1, 0);
        for spot in &self.spots {
            let mut span = NOWHERE;
            if spot.reach > 0.0 {
                let reach = if any_order { 0.0 } else { spot.reach + room };
                let ends = [0, 1].map(|k| {
                    let [a, b] = [-reach, reach].map(|r| (spot.at[k] + r) * scale);
                    let seen = any_order || (b >= 0.0 && a < last[k] + 1.0);
                    seen.then(|| [a, b].map(|v| v.clamp(0.0, last[k]) as u8))
                });
                if let [Some([left, right]), Some([top, bottom])] = ends {
                    span = [left, right, top, bottom];
                }
            }
            for t in reached(span, grid[0]) {
                self.starts[t + 1] += 1;
            }
            self.spans.push(span);
        }
        let mut sum = 0;
        for start in &mut self.starts {
            sum += *start;
            *start = sum;
        }
        // A few very large ones among many small ones would be drawn many times.
        if sum as usize > count * 2 {
            return whole(count);
        }
        self.sorted.clear();
        self.sorted.extend_from_slice(&order[from..]);
        order.resize(from + sum as usize, 0);
        let mut next = self.starts.clone();
        for i in &self.sorted {
            for t in reached(self.spans[*i as usize], grid[0]) {
                order[from + next[t] as usize] = *i;
                next[t] += 1;
            }
        }
        if any_order {
            return whole(sum as usize);
        }
        let shift = u32::from(half);
        let size = [size.0, size.1].map(|v| v.div_ceil(1 << shift));
        let side = side >> shift;
        (0..grid[0] * grid[1])
            .filter_map(|t| {
                let instances = self.starts[t as usize]..self.starts[t as usize + 1];
                let [x, y] = [t % grid[0] * side, t / grid[0] * side];
                (!instances.is_empty()).then(|| Tile {
                    pixels: Some([x, y, side.min(size[0] - x), side.min(size[1] - y)]),
                    instances,
                })
            })
            .collect()
    }
}

/// Sorts by distance with two rounds of 256 buckets, over 65536 even steps between the
/// nearest and the farthest. Things at the same step keep their order.
struct Sorter {
    keys: Vec<(u32, u32)>,
    other: Vec<(u32, u32)>,
}

impl Sorter {
    const fn new() -> Self {
        Self {
            keys: Vec::new(),
            other: Vec::new(),
        }
    }

    /// Appends the numbers that come with the depths to `out`, the farthest first.
    fn back_to_front(&mut self, items: impl Iterator<Item = (f32, u32)>, out: &mut Vec<u32>) {
        let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
        self.keys.clear();
        self.keys.extend(items.map(|(depth, i)| {
            (low, high) = (low.min(depth), high.max(depth));
            (depth.to_bits(), i)
        }));
        if self.keys.is_empty() {
            return;
        }
        let scale = 65535.0 / (high - low).max(f32::MIN_POSITIVE);
        let mut counts = [[0_u32; 256]; 2];
        for (key, _) in &mut self.keys {
            *key = (((high - f32::from_bits(*key)) * scale) as u32).min(65535);
            counts[0][(*key & 255) as usize] += 1;
            counts[1][(*key >> 8) as usize] += 1;
        }
        self.other.clear();
        self.other.resize(self.keys.len(), (0, 0));
        for (round, counts) in counts.iter_mut().enumerate() {
            let mut sum = 0;
            for count in counts.iter_mut() {
                (*count, sum) = (sum, sum + *count);
            }
            for &(key, i) in &self.keys {
                let slot = &mut counts[(key >> (8 * round) & 255) as usize];
                self.other[*slot as usize] = (key, i);
                *slot += 1;
            }
            std::mem::swap(&mut self.keys, &mut self.other);
        }
        out.extend(self.keys.iter().map(|(_, i)| i));
    }
}

#[cfg(test)]
mod tests {
    use super::super::RibbonPoint;
    use super::*;

    #[test]
    fn sorting_puts_the_farthest_first() {
        let mut sorter = Sorter::new();
        for (count, scale) in [(1_u32, 1.0_f32), (5, 1e-3), (5000, 40.0), (100_000, 300.0)] {
            // Not in any order, on both sides of the eye.
            let depth =
                |i: u32| ((i.wrapping_mul(2_654_435_761) >> 8) as f32 / 1.7e7 - 0.2) * scale;
            let mut out = vec![7];
            sorter.back_to_front((0..count).map(|i| (depth(i), i)), &mut out);
            assert_eq!(out.len(), count as usize + 1);
            assert_eq!(out[0], 7);
            let mut there = vec![false; count as usize];
            for w in out[1..].windows(2) {
                // Up to one step out of order.
                assert!(depth(w[1]) <= depth(w[0]) + 2e-5 * scale);
            }
            out[1..].iter().for_each(|i| there[*i as usize] = true);
            assert!(there.iter().all(|t| *t));
        }
        let mut same = Vec::new();
        sorter.back_to_front([(2.0, 4), (2.0, 1), (3.0, 9)].into_iter(), &mut same);
        assert_eq!(same, [9, 4, 1]);
    }

    #[test]
    fn numbers_lie_where_the_shader_reads_them() {
        assert_eq!(size_of::<Particle>(), 14 * 4);
        assert_eq!(size_of::<RibbonPoint>(), 9 * 4);
        let module = wgpu::naga::front::wgsl::parse_str(&super::super::pipelines::source(
            Sampling::Four,
            "puffs",
        ))
        .expect("puffs");
        let span = module.types.iter().find_map(|(_, t)| match &t.inner {
            wgpu::naga::TypeInner::Struct { span, .. } if t.name.as_deref() == Some("Puffs") => {
                Some(*span as usize)
            }
            _ => None,
        });
        assert_eq!(span, Some(size_of::<Packed>()));
    }
}

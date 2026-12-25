//! Particles and trails: which are drawn, and in what order.
use super::light::View;
use super::marks::covered;
use super::model::Picture;
use super::pipelines::{DEPTH, Layouts, ModelPipelines, PuffPipelines, VEIL};
use super::renderer::{Stream, bind, color_target, extent, texture};
use super::{Blend, Facing, ParticleBatch, ParticleLook, RibbonBatch, Vec3, dot, sub};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, bytes_of, cast_slice};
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
    picture: Option<(wgpu::TextureView, [u32; 2])>,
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
    /// What the depth comes from.
    lower: wgpu::BindGroup,
    over: wgpu::BindGroup,
    /// The same with the samples of the scene.
    resolve: wgpu::BindGroup,
}

impl Layer {
    fn new(device: &wgpu::Device, layouts: &Layouts, scene: &Scene, half: bool) -> Self {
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
        ];
        let from = [globals, TextureView(scene.depth)];
        Self {
            lower: bind(device, "layer depth", &layouts.distance, &from),
            over: bind(device, "veil", &layouts.veil, &all[..4]),
            resolve: bind(device, "veiled", &layouts.veiled, &all),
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

/// Everything of one look, ready to draw.
pub(super) struct Cloud {
    /// Distance along the view.
    pub depth: f32,
    /// Whether it goes to the layer of half size.
    pub half: bool,
    /// Pixels that hold all of it: left, top, width and height.
    area: [u32; 4],
    ribbon: bool,
    count: u32,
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
}

pub(super) struct Particles {
    slots: Vec<Slot>,
    /// Made with the first particle.
    pipelines: Option<PuffPipelines>,
    light: wgpu::TextureFormat,
    points: Stream,
    order: Stream,
    sorter: Sorter,
}

impl Particles {
    pub(super) const fn new(light: wgpu::TextureFormat) -> Self {
        Self {
            slots: Vec::new(),
            pipelines: None,
            light,
            points: Stream::new("particles"),
            order: Stream::new("particle order"),
            sorter: Sorter::new(),
        }
    }

    fn picture(&self, id: PictureId) -> Option<&(wgpu::TextureView, [u32; 2])> {
        let slot = self.slots.get(id.slot as usize)?;
        slot.picture.as_ref().filter(|_| slot.turn == id.turn)
    }

    pub(super) fn add(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        pictures: &ModelPipelines,
        picture: &Picture,
    ) -> PictureId {
        let size = [picture.width, picture.height];
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let view = pictures.upload(ctx, layouts, size.into(), format, &picture.rgba);
        let free = self.slots.iter().position(|s| s.picture.is_none());
        let slot = free.unwrap_or_else(|| {
            self.slots.push(Slot {
                turn: 0,
                picture: None,
            });
            self.slots.len() - 1
        });
        self.slots[slot].picture = Some((view, size));
        PictureId {
            slot: slot as u32,
            turn: self.slots[slot].turn,
        }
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
        let mut parts: Vec<Part> = Vec::new();
        let mut order = Vec::new();
        for batch in particles {
            let Some(area) = seen(batch.bounds, batch.particles.len()) else {
                continue;
            };
            let from = order.len();
            let depths = batch.particles.iter().map(|p| (along(p.position), p.size));
            // Behind the eye there is nothing to draw, and light adds up the same in any order.
            let (mut covers, mut wide) = (0.0_f32, 0.0_f32);
            let mut shown = |(z, size): (f32, f32)| {
                if !(z.is_finite() && (view.parallel || z > 0.0) && size > 0.0) {
                    return None;
                }
                let across = pixels * size / if view.parallel { 1.0 } else { z.max(size) };
                covers += across * across;
                wide += across * across * across;
                Some(z)
            };
            let depths = (0..).zip(depths).filter_map(|(i, d)| Some((shown(d)?, i)));
            if batch.look.blend == Blend::Add {
                order.extend(depths.map(|(_, i)| i));
            } else {
                self.sorter.back_to_front(depths, &mut order);
            }
            let bytes = cast_slice(batch.particles);
            let depth = along(batch.bounds.0);
            parts.push(Part {
                bytes,
                look: batch.look,
                order: from..order.len(),
                depth,
                // The width at the average pixel that they cover.
                half: wide > LARGE_PX * covers,
                area,
                ribbon: false,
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
            });
        }
        parts.retain(|part| !part.order.is_empty());
        parts.sort_by(|a, b| b.depth.total_cmp(&a.depth));
        let mut turns = 0;
        let mut last = None;
        for part in parts.iter_mut().rev() {
            part.half &= turns < TURNS;
            turns += usize::from(last.replace(part.half) != Some(part.half));
        }
        if parts.is_empty() {
            return Vec::new();
        }
        let (device, light) = (&ctx.device, self.light);
        self.pipelines
            .get_or_insert_with(|| PuffPipelines::new(device, layouts, light));
        let sources: Vec<&[u8]> = parts.iter().map(|part| part.bytes).collect();
        self.points.write_parts(ctx, &sources);
        self.order.write(ctx, &order);
        let (Some(points), Some(order)) = (&self.points.buffer, &self.order.buffer) else {
            return Vec::new();
        };
        let mut first = 0;
        let mut out = Vec::new();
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
                .get_or_insert_with(|| Layer::new(device, layouts, scene, part.half));
            use wgpu::BindingResource::TextureView;
            let group = bind(
                device,
                "particles",
                &layouts.puffs,
                &[
                    data.as_entire_binding(),
                    points.as_entire_binding(),
                    order.as_entire_binding(),
                    TextureView(picture.map_or(scene.nothing, |p| &p.0)),
                    TextureView(&layer.depth),
                ],
            );
            out.push(Cloud {
                depth: part.depth,
                half: part.half,
                area: part.area,
                ribbon: part.ribbon,
                count: part.order.len() as u32,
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
                (layer, &self.pipelines, on.clone().next().is_some())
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
        let Some(pipelines) = &self.pipelines else {
            return;
        };
        for cloud in clouds {
            pass.set_pipeline(if cloud.ribbon {
                &pipelines.ribbons
            } else {
                &pipelines.particles
            });
            pass.set_bind_group(2, &cloud.group, &[]);
            pass.draw(0..4, 0..cloud.count);
        }
    }

    /// Lays a filled layer over the scene. Changes bind group 0 and the scissors.
    pub(super) fn lay(&self, pass: &mut wgpu::RenderPass, layer: &Layer, clouds: &[&Cloud]) {
        if let (Some(pipelines), Some(first)) = (&self.pipelines, clouds.first()) {
            let [x, y, width, height] = area(clouds.iter().copied());
            pass.set_scissor_rect(x, y, width, height);
            pass.set_bind_group(0, &layer.over, &[]);
            for pipeline in &pipelines.veils[usize::from(first.half)] {
                pass.set_pipeline(pipeline);
                pass.draw(0..3, 0..1);
            }
        }
    }

    /// Resolves the part of the scene that a filled layer covers, together with the layer.
    pub(super) fn resolve(&self, pass: &mut wgpu::RenderPass, layer: &Layer, clouds: &[&Cloud]) {
        if let (Some(pipelines), Some(first)) = (&self.pipelines, clouds.first()) {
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
    use super::super::{Particle, RibbonPoint};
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
        let module = wgpu::naga::front::wgsl::parse_str(super::super::pipelines::source("puffs"))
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

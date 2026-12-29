//! Blades of grass, packed for the card in patches that can be culled.
use super::cover::{Leaves, cell_of};
use super::describe::{Blade, Press};
use super::light::View;
use super::pipelines::{Layouts, Sampling, layout, source};
use super::plants::next_id;
use super::renderer::{bind, tint, unorm8x4};
use super::texture::half;
use super::timing::{Part, Stamps};
use super::trodden::Trodden;
use super::{Vec3, dot, sub};
use crate::GpuContext;
use std::collections::BTreeMap;
use std::ops::{Range, RangeInclusive};

/// Side of a patch in metres.
const PATCH_M: f32 = 12.0;
/// How far one sees the grass of a [`super::World`].
const REACH_M: f32 = 42.0;
/// The first blades vanish at this share of the reach. grass.wgsl has the same number.
const THINS: f32 = 0.38;
/// Frames that the blades of a patch stay on the card while nobody sees them.
const IDLE: u32 = 240;

/// Root, then unorm8x4 yaw, sway, lean and luck, then unorm8x3 colour and four bits each for how much the
/// ground rises along x and z, then reach and height in half floats.
pub(super) type PackedBlade = [u32; 6];

/// Blades of grass that stand close together. A frame draws those in reach and in view.
#[derive(Debug)]
pub struct Meadow {
    id: u64,
    /// Those that are seen from farthest away come first.
    blades: Vec<PackedBlade>,
    center: Vec3,
    radius: f32,
    reach: f32,
    tallest: f32,
    /// How far other blades grow from a root.
    spread: f32,
    leaves: Leaves,
}

impl Meadow {
    /// Nothing of it is seen beyond `reach` metres from the eye. `sway` is how far wind bends it, up
    /// to one.
    pub fn new(blades: &[Blade], reach: f32, sway: f32) -> Result<Self, String> {
        if !(reach > 0.0 && reach.is_finite() && sway.is_finite()) {
            return Err(format!("grass that reaches {reach} m and sways by {sway}"));
        }
        let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        let mut tallest = 0.0_f32;
        let mut packed = Vec::with_capacity(blades.len());
        let mut leaves: BTreeMap<[i32; 2], f32> = BTreeMap::new();
        let slopes = Slopes::new(blades);
        for blade in blades {
            let numbers = blade.root.iter().chain(&blade.color);
            let numbers = numbers.chain([&blade.yaw, &blade.height, &blade.lean]);
            if !numbers.clone().all(|v| v.is_finite()) {
                return Err("a blade of grass with a number that is not finite".into());
            }
            for k in 0..3 {
                lo[k] = lo[k].min(blade.root[k]);
                hi[k] = hi[k].max(blade.root[k]);
            }
            tallest = tallest.max(blade.height);
            *leaves
                .entry(cell_of(blade.root[0], blade.root[2]))
                .or_default() += leaf_area(blade.height);
            let turn = (blade.yaw / std::f32::consts::TAU).rem_euclid(1.0);
            // Anything that differs between neighbours will do to stagger where blades fade.
            let luck = (blade.root[0] * 7.13 + blade.root[2] * 3.71 + turn * 7.31).rem_euclid(1.0);
            let [x, y, z] = blade.root.map(f32::to_bits);
            packed.push([
                x,
                y,
                z,
                unorm8x4([turn, sway, 0.5 + 0.5 * blade.lean, luck]),
                tint(blade.color, 0.0) | slopes.at(blade.root) << 24,
                u32::from(half(reach)) | u32::from(half(blade.height)) << 16,
            ]);
        }
        packed.sort_by_key(|blade| std::cmp::Reverse(luck_of(blade)));
        let span = sub(hi, lo);
        let empty = packed.is_empty();
        Ok(Self {
            id: next_id(),
            blades: packed,
            center: if empty {
                [0.0; 3]
            } else {
                std::array::from_fn(|k| 0.5 * (lo[k] + hi[k]))
            },
            // Blades reach past their roots.
            radius: if empty {
                0.0
            } else {
                0.5 * dot(span, span).sqrt() + tallest * TALLER
            },
            reach,
            tallest,
            // As far as half of the way to the next root, more or less.
            spread: (0.6 * (span[0] * span[2] / blades.len().max(1) as f32).sqrt())
                .clamp(0.01, 0.12),
            leaves: leaves.into_iter().collect(),
        })
    }

    pub(super) const fn id(&self) -> u64 {
        self.id
    }

    pub(super) fn leaves(&self) -> &Leaves {
        &self.leaves
    }

    /// The first and the last cell of the ground that it may have leaves over.
    pub(super) fn cells(&self) -> ([i32; 2], [i32; 2]) {
        let [x, _, z] = self.center;
        let r = self.radius;
        (cell_of(x - r, z - r), cell_of(x + r, z + r))
    }

    /// Share of its blades that one sees from so far away.
    pub(super) fn share_at(&self, away: f32) -> f32 {
        ((1.0 - away / self.reach) / (1.0 - THINS)).clamp(0.0, 1.0)
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.blades.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.blades.is_empty()
    }

    /// How many of its blades, from the first, somebody there may see.
    fn seen_by(&self, view: &View) -> u32 {
        if self.is_empty() || !view.sees(self.center, self.radius) {
            return 0;
        }
        let away = view.looks_away(self.center);
        let nearest = if view.parallel {
            away
        } else {
            away - self.radius
        };
        let least = (nearest / self.reach - THINS) / (1.0 - THINS) * 255.0;
        self.blades
            .partition_point(|blade| f32::from(luck_of(blade)) >= least) as u32
    }
}

/// How much the ground rises below the roots of a meadow, as they show it: in each cell, and all in all for
/// cells with too few of them.
struct Slopes(BTreeMap<[i32; 2], Fit>, [f32; 2]);

/// What a plane through points needs: their number, the sums of x, y and z, and those of xx, xz, zz, xy and zy.
/// All of them from the first one.
struct Fit {
    first: Vec3,
    sums: [f32; 9],
}

impl Slopes {
    /// Metres along a side of what has one slope.
    const CELL_M: f32 = 1.5;

    fn cell(root: Vec3) -> [i32; 2] {
        [root[0], root[2]].map(|v| (v / Self::CELL_M).floor() as i32)
    }

    fn new(blades: &[Blade]) -> Self {
        let mut cells: BTreeMap<[i32; 2], Fit> = BTreeMap::new();
        let mut all = Fit::from(blades.first().map_or([0.0; 3], |blade| blade.root));
        for &Blade { root, .. } in blades {
            all.add(root);
            let cell = cells.entry(Self::cell(root));
            cell.or_insert_with(|| Fit::from(root)).add(root);
        }
        Self(cells, all.slope().unwrap_or_default())
    }

    /// The rise along x in the lower four bits and along z in the upper, from -1 to 1 in steps of a seventh.
    fn at(&self, root: Vec3) -> u32 {
        let own = self.0.get(&Self::cell(root)).and_then(Fit::slope);
        let [x, z] = own.unwrap_or(self.1);
        let bits = |v: f32| ((v.clamp(-1.0, 1.0) + 1.0) * 7.0).round() as u32;
        bits(x) | bits(z) << 4
    }
}

impl Fit {
    const fn from(first: Vec3) -> Self {
        let sums = [0.0; 9];
        Self { first, sums }
    }

    fn add(&mut self, point: Vec3) {
        let [x, y, z] = sub(point, self.first);
        let new = [1.0, x, y, z, x * x, x * z, z * z, x * y, z * y];
        for (sum, new) in self.sums.iter_mut().zip(new) {
            *sum += new;
        }
    }

    /// `None` for points in a line, or a few close together, which tell nothing about the ground.
    fn slope(&self) -> Option<[f32; 2]> {
        let [n, x, y, z, xx, xz, zz, xy, zy] = self.sums;
        let [xx, xz, zz] = [xx - x * x / n, xz - x * z / n, zz - z * z / n];
        let [xy, zy] = [xy - x * y / n, zy - z * y / n];
        let whole = xx * zz - xz * xz;
        (whole > 1e-3).then(|| [(xy * zz - zy * xz) / whole, (zy * xx - xy * xz) / whole])
    }
}

/// Square metres of all blades that grow from a root of this height, as grass.wgsl makes them: a full shape
/// has 0.7 of the area around it, and all but the first blade are 0.85 times as tall on average.
fn leaf_area(height: f32) -> f32 {
    2.0 * half_width(height) * height * 0.7 * (0.15 + 0.85 * MOST)
}

/// Half the width of a blade that has all others beside it.
fn half_width(height: f32) -> f32 {
    0.0024 + 0.009 * height
}

const fn luck_of(blade: &PackedBlade) -> u8 {
    (blade[3] >> 24) as u8
}

/// The grass of a whole world.
pub(super) fn meadows(blades: &[Blade]) -> Result<Vec<Meadow>, String> {
    let mut cells: BTreeMap<[i32; 2], Vec<Blade>> = BTreeMap::new();
    for blade in blades {
        let cell = [blade.root[0], blade.root[2]].map(|v| (v / PATCH_M).floor() as i32);
        cells.entry(cell).or_default().push(*blade);
    }
    let cells = cells.values();
    cells
        .map(|blades| Meadow::new(blades, REACH_M, 1.0))
        .collect()
}

/// One blade as `grass.wgsl` hands it on.
pub(super) type DrawnBlade = [u32; 8];

/// Rows of vertices over the root, for blades that are large in the picture and for smaller ones.
pub(super) const ROWS: [u32; 4] = [7, 4, 2, 1];
/// Which of them the blades of each ring around the eye have.
const FORMS: [usize; 8] = [0, 1, 1, 1, 1, 2, 2, 3];
/// So many pixels high the tallest blade is where a ring ends. grass.wgsl has the same numbers, and those
/// after them.
const RINGS: [f32; 7] = [150.0, 90.0, 55.0, 36.0, 24.0, 15.0, 9.0];
/// Half the width of a blade at a distance, in pixels.
const WIDE: f32 = 1.1;
/// Blades that a root has at most.
const MOST: f32 = 4.0;
/// How much taller than it is said to be a blade can come out, with how far it leans.
const TALLER: f32 = 1.5;
/// Blades of each ring that there is room for at most, 32 bytes each.
const ROOM: u32 = 1 << 20;

/// As in grass.wgsl.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Plot {
    first: u32,
    before: u32,
    count: u32,
    spread: f32,
    tallest: f32,
    pad: [u32; 3],
}

/// As in grass.wgsl.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Lawn {
    plots: u32,
    groups: u32,
    most: f32,
    pad: f32,
    first: [u32; 8],
    room: [u32; 8],
}

/// Roots that one step of the first shader looks at together, and how many such groups lie side by side. As in
/// grass.wgsl.
const GROUP: u32 = 64;
const ACROSS: u32 = 32_768;

/// A patch in view.
pub(super) struct Patch {
    /// Where its roots begin in the pool.
    first: u32,
    pub count: u32,
    /// How far away the nearest blade is at least.
    pub away: f32,
    /// And how much further the last one can be.
    deep: f32,
    spread: f32,
    tallest: f32,
}

/// The ring that a blade is in where a pixel shows so many metres, by the tallest of its patch.
fn ring_of(tallest: f32, pixel: f32) -> usize {
    RINGS.iter().filter(|r| tallest < **r * pixel).count()
}

/// The rings that blades can be in which are at least `away` metres off, and at most `deep` more. `pixel` is how many
/// metres one shows at a distance.
fn rings_between(
    tallest: f32,
    (away, deep): (f32, f32),
    pixel: impl Fn(f32) -> f32,
) -> RangeInclusive<usize> {
    let [near, far] = [away, away + deep].map(|d| ring_of(tallest, pixel(d).max(1e-6)));
    near..=far
}

/// How far away the blades of each ring are at least.
fn begins(tallest: f32, reach: (f32, f32), pixel: impl Fn(f32) -> f32) -> [f32; 8] {
    let (rings, away) = (rings_between(tallest, reach, &pixel), reach.0);
    std::array::from_fn(|ring| match ring {
        _ if !rings.contains(&ring) => f32::INFINITY,
        _ if ring == *rings.start() => away,
        _ => away.max(0.999 * tallest / (RINGS[ring - 1] * pixel(1.0))),
    })
}

/// The parts of a row that nobody uses, from the first on. No two of them touch.
#[derive(Debug, Default)]
struct Gaps(Vec<Range<u32>>);

impl Gaps {
    /// The first place with so much room.
    fn take(&mut self, count: u32) -> Option<u32> {
        let fits = |gap: &Range<u32>| gap.end - gap.start >= count;
        let at = self.0.iter().position(fits)?;
        let first = self.0[at].start;
        self.0[at].start += count;
        if self.0[at].is_empty() {
            self.0.remove(at);
        }
        Some(first)
    }

    fn give_back(&mut self, mut free: Range<u32>) {
        let at = self.0.partition_point(|gap| gap.start < free.start);
        if self.0.get(at).is_some_and(|next| next.start == free.end) {
            free.end = self.0.remove(at).end;
        }
        match at.checked_sub(1).map(|before| &mut self.0[before]) {
            Some(before) if before.end == free.start => before.end = free.end,
            _ => self.0.insert(at, free),
        }
    }

    fn room(&self) -> u32 {
        self.0.iter().map(|gap| gap.end - gap.start).sum()
    }
}

/// The roots of all patches that are or were in view.
struct Pool {
    buffer: wgpu::Buffer,
    /// How many there is room for.
    size: u32,
    gaps: Gaps,
    /// Where those of each patch are, and for how many frames nobody has seen it.
    held: BTreeMap<u64, (Range<u32>, u32)>,
}

impl Pool {
    fn buffer(device: &wgpu::Device, size: u32) -> wgpu::Buffer {
        use wgpu::BufferUsages as Usage;
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("roots of grass"),
            size: u64::from(size) * size_of::<PackedBlade>() as u64,
            usage: Usage::STORAGE | Usage::COPY_DST | Usage::COPY_SRC,
            mapped_at_creation: false,
        })
    }

    fn new(device: &wgpu::Device) -> Self {
        Self {
            buffer: Self::buffer(device, 1),
            size: 0,
            gaps: Gaps::default(),
            held: BTreeMap::new(),
        }
    }

    /// Makes room for so many more. Returns whether the card can have that.
    fn grow(&mut self, ctx: &GpuContext, more: u32) -> bool {
        let limits = &ctx.limits;
        let most = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        let most = (most / size_of::<PackedBlade>() as u64).min(u64::from(u32::MAX / 6)) as u32;
        // A little at a time would copy everything again and again.
        let size =
            (u64::from(self.size) + u64::from(more.max(self.size / 4))).min(u64::from(most)) as u32;
        if size - self.size < more {
            return false;
        }
        let buffer = Self::buffer(&ctx.device, size);
        if self.size > 0 {
            let mut encoder = ctx.device.create_command_encoder(&Default::default());
            encoder.copy_buffer_to_buffer(&self.buffer, 0, &buffer, 0, self.buffer.size());
            ctx.queue.submit([encoder.finish()]);
        }
        self.gaps.give_back(self.size..size);
        (self.buffer, self.size) = (buffer, size);
        true
    }

    /// Forgets those that nobody has seen for long.
    fn rest(&mut self) {
        let gaps = &mut self.gaps;
        self.held.retain(|_, (place, idle)| {
            *idle += 1;
            if *idle >= IDLE {
                gaps.give_back(place.clone());
            }
            *idle < IDLE
        });
    }

    /// Where the roots of a meadow are, which it brings if they are not there. `None` if the card has no room.
    fn bring(&mut self, ctx: &GpuContext, meadow: &Meadow) -> Option<u32> {
        if let Some((place, idle)) = self.held.get_mut(&meadow.id) {
            *idle = 0;
            return Some(place.start);
        }
        let count = meadow.blades.len() as u32;
        let first = match self.gaps.take(count) {
            Some(first) => first,
            None if self.grow(ctx, count) => self.gaps.take(count)?,
            None => return None,
        };
        let to = u64::from(first) * size_of::<PackedBlade>() as u64;
        ctx.queue
            .write_buffer(&self.buffer, to, bytemuck::cast_slice(&meadow.blades));
        self.held.insert(meadow.id, (first..first + count, 0));
        Some(first)
    }
}

struct Works {
    find: wgpu::ComputePipeline,
    ask: wgpu::ComputePipeline,
    grow: wgpu::ComputePipeline,
    end: wgpu::ComputePipeline,
}

/// Where blades go before they are drawn.
struct Room {
    blades: wgpu::Buffer,
    draws: wgpu::Buffer,
    plots: wgpu::Buffer,
    field: wgpu::Buffer,
    found: wgpu::Buffer,
    ask: wgpu::Buffer,
    /// What to look through, what for, and what becomes of it.
    groups: [wgpu::BindGroup; 3],
    many: u32,
    patches: u32,
    roots: u32,
    /// How large the pool was.
    pool: u32,
}

/// The grass that is on the card.
pub(super) struct Grass {
    roots: Pool,
    layouts: [wgpu::BindGroupLayout; 3],
    works: Option<Works>,
    room: Option<Room>,
    /// Where each ring begins.
    first: [u32; 9],
    /// How far away its blades are at least.
    begins: [f32; 8],
    pub(super) trodden: Trodden,
}

impl Grass {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let storage = |read_only| buffer(wgpu::BufferBindingType::Storage { read_only });
        let numbers = buffer(wgpu::BufferBindingType::Uniform);
        let compute = wgpu::ShaderStages::COMPUTE;
        let exact = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        Self {
            roots: Pool::new(device),
            layouts: [
                (
                    "roots of grass",
                    vec![storage(true), storage(true), numbers],
                ),
                ("roots in view", vec![storage(false), storage(false)]),
                (
                    "blades of grass",
                    vec![storage(false), storage(false), exact, storage(true)],
                ),
            ]
            .map(|(label, types)| layout(device, label, compute, &types)),
            works: None,
            room: None,
            first: [0; 9],
            begins: [f32::INFINITY; 8],
            trodden: Trodden::new(device),
        }
    }

    /// Pushes over what stands below all of these.
    pub(super) fn press(&mut self, ctx: &GpuContext, eye: Vec3, seconds: f32, all: &[Press]) {
        self.trodden.press(ctx, eye, seconds, all);
    }

    /// Finds what is in view of all patches, how many roots of each, and how far away they are. Sends
    /// those that the card does not have yet.
    pub(super) fn gather<'a>(
        &mut self,
        ctx: &GpuContext,
        view: &View,
        percent: u32,
        all: impl Iterator<Item = &'a Meadow>,
    ) -> Vec<Patch> {
        self.roots.rest();
        let mut seen = Vec::new();
        for meadow in all {
            // The ones that go first are spread evenly, as with distance.
            let most = meadow.len() as u64 * u64::from(percent) / 100;
            let count = u64::from(meadow.seen_by(view)).min(most) as u32;
            if count > 0 {
                seen.push((meadow, count));
            }
        }
        // All at once if many are new.
        let new = seen
            .iter()
            .filter(|(m, _)| !self.roots.held.contains_key(&m.id));
        let new: u64 = new.map(|(m, _)| m.len() as u64).sum();
        let room = u64::from(self.roots.gaps.room());
        if new > room {
            self.roots
                .grow(ctx, (new - room).min(u64::from(u32::MAX)) as u32);
        }
        let mut out = Vec::new();
        for (meadow, count) in seen {
            let Some(first) = self.roots.bring(ctx, meadow) else {
                continue;
            };
            let away = view.looks_away(meadow.center);
            out.push(Patch {
                first,
                count,
                away: (away - meadow.radius).max(0.0),
                deep: 2.0 * meadow.radius,
                spread: meadow.spread,
                tallest: meadow.tallest,
            });
        }
        // Near ones hide what is behind them.
        out.sort_by(|a, b| a.away.total_cmp(&b.away));
        out
    }

    /// Finds the blades that a picture shows, and their light. `pixel` is how many metres one shows at a
    /// distance, and `frame` and `world` are what the scene is drawn with.
    #[expect(clippy::too_many_arguments, reason = "all of it is needed once")]
    pub(super) fn grow(
        &mut self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        layouts: &Layouts,
        [frame, world]: [&wgpu::BindGroup; 2],
        patches: &[Patch],
        pixel: impl Fn(f32) -> f32,
        percent: u32,
        stamps: Stamps,
    ) {
        if patches.is_empty() {
            return;
        }
        let device = &ctx.device;
        let works = self
            .works
            .get_or_insert_with(|| works(device, layouts, &self.layouts));
        let most = (MOST * percent as f32 / 100.0).clamp(1.0, MOST);
        // No more than this can come out of the shader.
        let mut room = [0_u64; 8];
        self.begins = [f32::INFINITY; 8];
        for patch in patches {
            let thin = half_width(patch.tallest);
            let reach = (patch.away, patch.deep);
            let nearest = begins(patch.tallest, reach, &pixel);
            for ring in rings_between(patch.tallest, reach, &pixel) {
                let near = pixel(nearest[ring]).max(1e-6);
                let many = (MOST * thin / (WIDE * near) + 0.2).min(most).ceil() as u64;
                room[ring] += u64::from(patch.count) * many;
                self.begins[ring] = self.begins[ring].min(nearest[ring]);
            }
        }
        let room = room.map(|room| room.min(u64::from(ROOM)) as u32);
        for (ring, room) in room.iter().enumerate() {
            self.first[ring + 1] = self.first[ring] + room;
        }
        let [first @ .., all] = self.first;
        let mut before = 0;
        let plots = patches.iter().map(|patch| {
            let plot = Plot {
                first: patch.first,
                before,
                count: patch.count,
                spread: patch.spread,
                tallest: patch.tallest,
                pad: [0; 3],
            };
            before += patch.count.div_ceil(GROUP);
            plot
        });
        let plots: Vec<Plot> = plots.collect();
        let groups = before;
        let count = patches.len() as u32;
        let roots = groups * GROUP;
        let had = self.room.take();
        let made = had.filter(|had| {
            let holds = had.many >= all && had.patches >= count && had.roots >= roots;
            holds && had.pool == self.roots.size
        });
        let made = self.room.insert(made.unwrap_or_else(|| {
            // Some more, so that it lasts for a while when somebody walks on.
            let more = |count: u32, step: u32| (count + count / 8).next_multiple_of(step);
            let (many, roots) = (more(all, 1 << 14), more(roots, 1 << 14));
            let patches = more(count, 16);
            let buffer = |label, size: u64, usage| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size,
                    usage,
                    mapped_at_creation: false,
                })
            };
            use wgpu::BufferUsages as Usage;
            let blades = u64::from(many) * size_of::<DrawnBlade>() as u64;
            let blades = buffer("blades of grass", blades, Usage::STORAGE | Usage::VERTEX);
            let draws = Usage::STORAGE | Usage::INDIRECT | Usage::COPY_DST;
            let draws = buffer("draws of grass", 128, draws);
            let plots = u64::from(patches) * size_of::<Plot>() as u64;
            let plots = buffer("patches of grass", plots, Usage::STORAGE | Usage::COPY_DST);
            let field = size_of::<Lawn>() as u64;
            let field = buffer("grass", field, Usage::UNIFORM | Usage::COPY_DST);
            let found = 8 + 8 * u64::from(roots);
            let found = buffer("roots in view", found, Usage::STORAGE | Usage::COPY_DST);
            let ask = buffer("work for grass", 16, Usage::STORAGE | Usage::INDIRECT);
            let given = [
                vec![
                    self.roots.buffer.as_entire_binding(),
                    plots.as_entire_binding(),
                    field.as_entire_binding(),
                ],
                vec![found.as_entire_binding(), ask.as_entire_binding()],
                vec![
                    blades.as_entire_binding(),
                    draws.as_entire_binding(),
                    wgpu::BindingResource::TextureView(&self.trodden.view),
                    found.as_entire_binding(),
                ],
            ];
            let bound = |k: usize| bind(device, "grass", &self.layouts[k], &given[k]);
            Room {
                groups: std::array::from_fn(bound),
                blades,
                draws,
                plots,
                field,
                found,
                ask,
                many,
                patches,
                roots,
                pool: self.roots.size,
            }
        }));
        let field = Lawn {
            plots: count,
            groups,
            most,
            pad: 0.0,
            first,
            room,
        };
        let draws = FORMS.map(|form| [2 * ROWS[form] + 1, 0, 0, 0]);
        let queue = &ctx.queue;
        queue.write_buffer(&made.plots, 0, bytemuck::cast_slice(&plots));
        queue.write_buffer(&made.field, 0, bytemuck::bytes_of(&field));
        queue.write_buffer(&made.found, 0, &[0; 8]);
        queue.write_buffer(&made.draws, 0, bytemuck::cast_slice(&draws));
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("grass"),
            timestamp_writes: stamps.compute(Part::Grass),
        });
        let [roots, find, grow] = &made.groups;
        pass.set_bind_group(0, frame, &[]);
        pass.set_bind_group(1, world, &[]);
        pass.set_bind_group(2, roots, &[]);
        pass.set_bind_group(3, find, &[]);
        pass.set_pipeline(&works.find);
        pass.dispatch_workgroups(groups.min(ACROSS), groups.div_ceil(ACROSS), 1);
        pass.set_pipeline(&works.ask);
        pass.dispatch_workgroups(1, 1, 1);
        pass.set_bind_group(3, grow, &[]);
        pass.set_pipeline(&works.grow);
        pass.dispatch_workgroups_indirect(&made.ask, 0);
        pass.set_pipeline(&works.end);
        pass.dispatch_workgroups(1, 1, 1);
    }

    /// Draws what [`Grass::grow`] has found, in rings that begin nearer than `within` metres.
    pub(super) fn draw(
        &self,
        pass: &mut wgpu::RenderPass,
        forms: &[wgpu::RenderPipeline; ROWS.len()],
        within: f32,
    ) {
        let Some(room) = &self.room else { return };
        let size = size_of::<DrawnBlade>() as u64;
        for (ring, form) in FORMS.into_iter().enumerate() {
            let [from, to] = [ring, ring + 1].map(|at| u64::from(self.first[at]) * size);
            if from < to && self.begins[ring] < within {
                pass.set_pipeline(&forms[form]);
                pass.set_vertex_buffer(0, room.blades.slice(from..to));
                pass.draw_indirect(&room.draws, ring as u64 * 16);
            }
        }
    }
}

fn works(
    device: &wgpu::Device,
    layouts: &Layouts,
    [roots, find, grow]: &[wgpu::BindGroupLayout; 3],
) -> Works {
    let module = super::pipelines::trusted(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("grass"),
            source: wgpu::ShaderSource::Wgsl(source(Sampling::One, "grass").into()),
        },
    );
    let layout = |last| {
        let groups = [&layouts.frame, &layouts.world, roots, last].map(Some);
        device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("grass"),
            bind_group_layouts: &groups,
            immediate_size: 0,
        })
    };
    let pipeline = |entry, layout: &wgpu::PipelineLayout| {
        crate::compute_pipeline(
            device,
            &wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            },
        )
    };
    let (first, second) = (layout(find), layout(grow));
    Works {
        find: pipeline("cs_find", &first),
        ask: pipeline("cs_ask", &first),
        grow: pipeline("cs_grass", &second),
        end: pipeline("cs_end", &second),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blades() -> Vec<Blade> {
        let blade = |i: i32| Blade {
            root: [
                (i * 37 % 100) as f32 - 50.0,
                (i % 7) as f32,
                (i * 61 % 90) as f32 - 45.0,
            ],
            yaw: i as f32,
            height: 0.3,
            lean: 0.0,
            color: [0.2, 0.3, 0.1],
        };
        (0..500).map(blade).collect()
    }

    #[test]
    fn every_blade_lands_in_one_patch_that_encloses_it() {
        let meadows = meadows(&blades()).unwrap();
        assert_eq!(meadows.iter().map(Meadow::len).sum::<usize>(), 500);
        for meadow in &meadows {
            for blade in &meadow.blades {
                let p: Vec3 = std::array::from_fn(|k| f32::from_bits(blade[k]));
                let d = sub(p, meadow.center);
                assert!(dot(d, d).sqrt() <= meadow.radius);
            }
        }
    }

    #[test]
    fn roots_tell_how_the_ground_rises() {
        let hill = |i: i32| {
            let [x, z] = [0.21 * (i % 30) as f32, 0.17 * (i / 30) as f32];
            Blade {
                root: [x, 100.0 + 3.0 / 7.0 * x - 5.0 / 7.0 * z, z],
                yaw: 0.0,
                height: 0.3,
                lean: 0.0,
                color: [0.2, 0.3, 0.1],
            }
        };
        let slopes = |blades: &[Blade]| -> Vec<u32> {
            let meadow = Meadow::new(blades, 20.0, 1.0).unwrap();
            meadow.blades.iter().map(|blade| blade[4] >> 24).collect()
        };
        let all: Vec<Blade> = (0..900).map(hill).collect();
        assert_eq!(slopes(&all), [10 | 2 << 4; 900]);
        // One alone says nothing about it.
        assert_eq!(slopes(&all[..1]), [7 | 7 << 4]);
    }

    #[test]
    fn places_that_are_free_again_grow_together() {
        let mut gaps = Gaps::default();
        gaps.give_back(0..100);
        let all: Vec<u32> = (0..4).map(|_| gaps.take(25).unwrap()).collect();
        assert_eq!(
            (all, gaps.take(1), gaps.room()),
            (vec![0, 25, 50, 75], None, 0)
        );
        gaps.give_back(50..75);
        gaps.give_back(0..25);
        assert_eq!((gaps.0.clone(), gaps.take(26)), (vec![0..25, 50..75], None));
        gaps.give_back(25..50);
        gaps.give_back(75..100);
        let first = gaps.0[0].clone();
        assert_eq!((gaps.0.len(), first, gaps.take(100)), (1, 0..100, Some(0)));
    }

    #[test]
    fn rings_say_how_near_their_blades_are() {
        let pixel = |away: f32| 0.0012 * away;
        for away in [0.0_f32, 3.0, 11.0, 30.0] {
            let (tallest, deep) = (0.4, 15.0);
            let rings = rings_between(tallest, (away, deep), pixel);
            let begins = begins(tallest, (away, deep), pixel);
            for step in 0..=1000 {
                let there = away + deep * step as f32 / 1000.0;
                let ring = ring_of(tallest, pixel(there).max(1e-6));
                assert!(rings.contains(&ring) && begins[ring] <= there);
            }
            let far = |ring: &usize| !rings.contains(ring);
            assert!((0..8).filter(far).all(|ring| begins[ring] == f32::INFINITY));
            assert!(rings.clone().skip(1).all(|ring| begins[ring] > away));
        }
    }

    #[test]
    fn only_blades_that_nobody_can_see_are_left_out() {
        let meadow = Meadow::new(&blades(), 200.0, 1.0).unwrap();
        for eye in [0.0_f32, 90.0, 150.0, 230.0, 400.0] {
            let camera = super::super::Camera {
                eye: [eye, 3.0, 0.0],
                forward: [-1.0, 0.0, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y: 1.0,
                near: 0.1,
                parallel: None,
            };
            let view = View::new(&camera, 1.5);
            let drawn = meadow.seen_by(&view) as usize;
            for (i, blade) in meadow.blades.iter().enumerate() {
                let root: Vec3 = std::array::from_fn(|k| f32::from_bits(blade[k]));
                let luck = f32::from(luck_of(blade)) / 255.0;
                let reach = 200.0 * (THINS + (1.0 - THINS) * luck);
                if view.sees(root, 0.3) && view.looks_away(root) < reach {
                    assert!(i < drawn, "blade {i} of {drawn} from {eye} m");
                }
            }
        }
    }
}

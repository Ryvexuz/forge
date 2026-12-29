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
use wgpu::util::DeviceExt;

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
struct Job {
    count: u32,
    most: f32,
    spread: f32,
    tallest: f32,
    first: [u32; 8],
    room: [u32; 8],
}

/// A patch in view.
pub(super) struct Patch {
    roots: wgpu::BindGroup,
    pub count: u32,
    /// How far away the nearest blade is at least.
    pub away: f32,
    /// And how much further the last one can be.
    deep: f32,
    spread: f32,
    tallest: f32,
}

struct Works {
    grow: wgpu::ComputePipeline,
    end: wgpu::ComputePipeline,
}

/// Where blades go before they are drawn.
struct Room {
    blades: wgpu::Buffer,
    draws: wgpu::Buffer,
    jobs: wgpu::Buffer,
    group: wgpu::BindGroup,
    many: u32,
    patches: u32,
}

/// The grass that is on the card.
pub(super) struct Grass {
    roots: BTreeMap<u64, (wgpu::BindGroup, u32)>,
    layouts: [wgpu::BindGroupLayout; 2],
    works: Option<Works>,
    room: Option<Room>,
    /// Where each ring begins.
    first: [u32; 9],
    pub(super) trodden: Trodden,
}

impl Grass {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let buffer = |ty, has_dynamic_offset| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset,
            min_binding_size: None,
        };
        let storage = |read_only| buffer(wgpu::BufferBindingType::Storage { read_only }, false);
        let numbers = buffer(wgpu::BufferBindingType::Uniform, true);
        let compute = wgpu::ShaderStages::COMPUTE;
        let exact = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        Self {
            roots: BTreeMap::new(),
            layouts: [
                layout(device, "roots of grass", compute, &[storage(true)]),
                layout(
                    device,
                    "blades of grass",
                    compute,
                    &[storage(false), storage(false), numbers, exact],
                ),
            ],
            works: None,
            room: None,
            first: [0; 9],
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
        self.roots.retain(|_, (_, idle)| {
            *idle += 1;
            *idle < IDLE
        });
        let mut out = Vec::new();
        for meadow in all {
            // The ones that go first are spread evenly, as with distance.
            let most = meadow.len() as u64 * u64::from(percent) / 100;
            let count = u64::from(meadow.seen_by(view)).min(most) as u32;
            if count == 0 {
                continue;
            }
            let (roots, idle) = self.roots.entry(meadow.id).or_insert_with(|| {
                let buffer = ctx
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("roots of grass"),
                        contents: bytemuck::cast_slice(&meadow.blades),
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                let given = [buffer.as_entire_binding()];
                (
                    bind(&ctx.device, "roots of grass", &self.layouts[0], &given),
                    0,
                )
            });
            *idle = 0;
            let away = view.looks_away(meadow.center);
            out.push(Patch {
                roots: roots.clone(),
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
        for patch in patches {
            let [near, far] = [patch.away, patch.away + patch.deep].map(|d| pixel(d).max(1e-6));
            let thin = half_width(patch.tallest);
            let many = (MOST * thin / (WIDE * near) + 0.2).min(most).ceil() as u64;
            let ring = |pixel: f32| RINGS.iter().filter(|r| patch.tallest < **r * pixel).count();
            for room in &mut room[ring(near)..=ring(far)] {
                *room += u64::from(patch.count) * many;
            }
        }
        let room = room.map(|room| room.min(u64::from(ROOM)) as u32);
        for (ring, room) in room.iter().enumerate() {
            self.first[ring + 1] = self.first[ring] + room;
        }
        let [first @ .., all] = self.first;
        let step = (size_of::<Job>() as u32)
            .next_multiple_of(device.limits().min_uniform_buffer_offset_alignment);
        let count = patches.len() as u32;
        let had = self.room.take();
        let made = had.filter(|had| had.many >= all && had.patches >= count);
        let made = self.room.insert(made.unwrap_or_else(|| {
            let (many, patches) = (all.next_power_of_two(), count.next_power_of_two());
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
            let jobs = u64::from(patches) * u64::from(step);
            let jobs = buffer("patches of grass", jobs, Usage::UNIFORM | Usage::COPY_DST);
            let job = wgpu::BufferBinding {
                buffer: &jobs,
                offset: 0,
                size: std::num::NonZeroU64::new(size_of::<Job>() as u64),
            };
            let given = [
                blades.as_entire_binding(),
                draws.as_entire_binding(),
                wgpu::BindingResource::Buffer(job),
                wgpu::BindingResource::TextureView(&self.trodden.view),
            ];
            Room {
                group: bind(device, "blades of grass", &self.layouts[1], &given),
                blades,
                draws,
                jobs,
                many,
                patches,
            }
        }));
        let mut jobs = vec![0_u8; patches.len() * step as usize];
        for (patch, to) in patches.iter().zip(jobs.chunks_mut(step as usize)) {
            let job = Job {
                count: patch.count,
                most,
                spread: patch.spread,
                tallest: patch.tallest,
                first,
                room,
            };
            to[..size_of::<Job>()].copy_from_slice(bytemuck::bytes_of(&job));
        }
        ctx.queue.write_buffer(&made.jobs, 0, &jobs);
        let draws = FORMS.map(|form| [2 * ROWS[form] + 1, 0, 0, 0]);
        ctx.queue
            .write_buffer(&made.draws, 0, bytemuck::cast_slice(&draws));
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("grass"),
            timestamp_writes: stamps.compute(Part::Grass),
        });
        pass.set_pipeline(&works.grow);
        pass.set_bind_group(0, frame, &[]);
        pass.set_bind_group(1, world, &[]);
        for (i, patch) in (0..).zip(patches) {
            pass.set_bind_group(2, &patch.roots, &[]);
            pass.set_bind_group(3, &made.group, &[i * step]);
            pass.dispatch_workgroups(patch.count.div_ceil(64), 1, 1);
        }
        pass.set_pipeline(&works.end);
        pass.dispatch_workgroups(1, 1, 1);
    }

    /// Draws what [`Grass::grow`] has found.
    pub(super) fn draw(
        &self,
        pass: &mut wgpu::RenderPass,
        forms: &[wgpu::RenderPipeline; ROWS.len()],
    ) {
        let Some(room) = &self.room else { return };
        let size = size_of::<DrawnBlade>() as u64;
        for (ring, form) in FORMS.into_iter().enumerate() {
            let [from, to] = [ring, ring + 1].map(|at| u64::from(self.first[at]) * size);
            if from < to {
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
    [roots, blades]: &[wgpu::BindGroupLayout; 2],
) -> Works {
    let module = super::pipelines::trusted(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("grass"),
            source: wgpu::ShaderSource::Wgsl(source(Sampling::One, "grass").into()),
        },
    );
    let groups = [&layouts.frame, &layouts.world, roots, blades].map(Some);
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("grass"),
        bind_group_layouts: &groups,
        immediate_size: 0,
    });
    let pipeline = |entry| {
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
    };
    Works {
        grow: pipeline("cs_grass"),
        end: pipeline("cs_end"),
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

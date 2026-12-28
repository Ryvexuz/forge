//! The waves and the foam that things leave behind in water.
//!
//! Two squares of heights go along with the eye, a fine one and one that is four times as wide. The shaders in
//! wakes_run.wgsl move them on, for the time since the last picture. They only have to look right, so the game's physics
//! knows nothing of them, and every computer of a game makes its own from where it shows things.
use super::describe::Stir;
use super::pipelines::{Sampling, layout, module};
use super::renderer::{bind, extent, texture};
use super::timing::{Part, Stamps};
use bytemuck::{Pod, Zeroable, bytes_of};
use std::collections::BTreeMap;

/// Cells along a side of a square, and how large they are in metres. As in the shaders.
const CELLS: u32 = 256;
const CELL_M: [f32; 2] = [0.25, 1.0];
/// Smaller pictures of a square, for far away. A cell of the last one covers sixteen of the first.
const LEVELS: u32 = 5;
/// Metres above still water that waves of things get at most, for what has to know what may be in view.
pub(super) const HIGHEST: f32 = 0.5;
/// Things that make waves at the same time at most. The nearest count.
const MOST: usize = 32;
/// Seconds between two pictures after which nothing goes on from the first one.
const PAUSE: f64 = 0.5;
/// Seconds after which waves are gone.
const GONE: f64 = 60.0;
/// Something that is further away than this in the next picture did not go there through the water.
const JUMP_M: f32 = 6.0;
/// Metres per second that make waves which can be seen.
const SLOWEST: f32 = 0.05;
const SHOWN: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// As in wakes_run.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
struct PackedStir {
    place: [f32; 4],
    size: [f32; 4],
    place_before: [f32; 4],
    size_before: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Step {
    middle: [f32; 4],
    run: [f32; 4],
    count: [u32; 4],
    stirs: [PackedStir; MOST],
}

/// What is on the graphics card. Only levels with water have it.
struct Card {
    step: wgpu::Buffer,
    /// Each way round: what is read, and what is written.
    turns: [wgpu::BindGroup; 2],
    halves: [Vec<wgpu::BindGroup>; 2],
    views: [wgpu::TextureView; 2],
    repeated: wgpu::Sampler,
    moves: [wgpu::ComputePipeline; 4],
    halve: wgpu::ComputePipeline,
}

#[derive(Default)]
pub(super) struct Wakes {
    card: Option<Card>,
    /// Read where nothing has made waves yet.
    blank: Option<(wgpu::TextureView, wgpu::Sampler)>,
    /// Where things were in the last picture.
    before: BTreeMap<u64, Stir>,
    /// Seconds at the last step.
    time: f64,
    /// Until when waves can be seen.
    until: Option<f64>,
    /// The middle of the squares, now and in the picture before.
    middle: [[f32; 2]; 2],
    /// Which of the two pictures is the newer one.
    now: usize,
    /// What the next [`Self::run`] does.
    next: Option<Step>,
    /// The older picture shows the waves as they were in the last picture.
    moved: bool,
}

impl Wakes {
    /// Whether there are any waves.
    pub(super) fn any(&self) -> bool {
        self.until.is_some()
    }

    /// Whether they are not where they were in the last picture.
    pub(super) fn moves(&self) -> bool {
        self.any() && self.moved
    }

    /// The middle of the squares by x and by z, now and in the last picture.
    pub(super) fn middles(&self) -> [f32; 4] {
        let [[x, z], before] = self.middle;
        let [last_x, last_z] = if self.moved { before } else { [x, z] };
        [x, z, last_x, last_z]
    }

    /// What the shaders of the surface read: the waves now and in the last picture.
    pub(super) fn seen(&self) -> Option<([&wgpu::TextureView; 2], &wgpu::Sampler)> {
        let last = if self.moved { 1 - self.now } else { self.now };
        match (&self.card, &self.blank) {
            (Some(card), _) => Some(([self.now, last].map(|at| &card.views[at]), &card.repeated)),
            (None, Some((view, sampler))) => Some(([view; 2], sampler)),
            _ => None,
        }
    }

    /// Makes what [`Self::seen`] needs.
    pub(super) fn ready(&mut self, device: &wgpu::Device) {
        if self.until.is_some() && self.card.is_none() {
            self.card = Some(Card::new(device));
            self.blank = None;
        } else if self.card.is_none() && self.blank.is_none() {
            let blank = device.create_texture(&wgpu::TextureDescriptor {
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                ..texture("no wakes", extent(1, 1, 2), SHOWN, 1)
            });
            let sampler = device.create_sampler(&Default::default());
            self.blank = Some((blank.create_view(&Default::default()), sampler));
        }
    }

    /// Takes in where things are at a time in seconds. `flow` is that of the water, in metres per second by x and by z.
    pub(super) fn stir(&mut self, stirs: &[Stir], eye: [f32; 2], flow: [f32; 2], time: f64) {
        self.next = None;
        self.moved = false;
        let seconds = time - self.time;
        if seconds == 0.0 {
            // The same moment once more, maybe from somewhere else.
            return;
        }
        self.time = time;
        let now = stirs.iter().map(|stir| (stir.id, *stir)).collect();
        let before = std::mem::replace(&mut self.before, now);
        if !(0.0..PAUSE).contains(&seconds) {
            self.until = None;
            return;
        }
        let run = seconds as f32;
        let reach = CELL_M[1] * CELLS as f32 * 0.5;
        let away = |stir: &Stir| (stir.at[0] - eye[0]).hypot(stir.at[1] - eye[1]);
        let pairs = stirs.iter().filter(|stir| away(stir) < reach);
        let pairs = pairs
            .filter_map(|stir| Some((away(stir), pack(before.get(&stir.id)?, stir, flow, run)?)));
        let mut near: Vec<(f32, PackedStir)> = pairs.collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        near.truncate(MOST);

        let fresh = self.until.is_none();
        if near.iter().any(|(_, stir)| stir.size[3] > SLOWEST) {
            self.until = Some(time + GONE);
        }
        self.until = self.until.filter(|until| *until > time);
        if self.until.is_none() {
            return;
        }
        self.middle = [eye, if fresh { eye } else { self.middle[0] }];
        self.now = 1 - self.now;
        self.moved = !fresh;
        let mut stirs = [PackedStir::default(); MOST];
        for (packed, (_, stir)) in stirs.iter_mut().zip(&near) {
            *packed = *stir;
        }
        self.next = Some(Step {
            middle: self.middles(),
            run: [
                run,
                flow[0] * run,
                flow[1] * run,
                f32::from(u8::from(fresh)),
            ],
            count: [near.len() as u32, 0, 0, 0],
            stirs,
        });
    }

    /// Moves the waves on.
    pub(super) fn run(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        stamps: Stamps,
    ) {
        let (Some(step), Some(card)) = (self.next.take(), &self.card) else {
            return;
        };
        queue.write_buffer(&card.step, 0, bytes_of(&step));
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("wakes"),
            timestamp_writes: stamps.compute(Part::Water),
        });
        let squares = CELL_M.len() as u32;
        // Two lines at once. Of the columns, those that belong together.
        let groups = [
            [CELLS / 2, 1, squares],
            [CELLS / 2 + 1, 1, squares],
            [CELLS / 2, 1, squares],
            [CELLS / 8, CELLS / 8, squares],
        ];
        pass.set_bind_group(0, &card.turns[self.now], &[]);
        for (pipeline, [x, y, z]) in card.moves.iter().zip(groups) {
            pass.set_pipeline(pipeline);
            pass.dispatch_workgroups(x, y, z);
        }
        pass.set_pipeline(&card.halve);
        for (level, half) in (1..).zip(&card.halves[self.now]) {
            let side = (CELLS >> level).div_ceil(8);
            pass.set_bind_group(0, half, &[]);
            pass.dispatch_workgroups(side, side, squares * 2);
        }
    }
}

/// Something that was in the water in the last picture, too. `None` if it cannot have gone from there to here.
fn pack(last: &Stir, now: &Stir, flow: [f32; 2], run: f32) -> Option<PackedStir> {
    // As if the water stood still.
    let from = [0, 1].map(|k| last.at[k] + flow[k] * run);
    let gone = (now.at[0] - from[0]).hypot(now.at[1] - from[1]);
    if gone > JUMP_M || now.deep.max(last.deep) <= 0.0 {
        return None;
    }
    // What is far below the surface hardly moves it.
    let felt = |stir: &Stir| {
        let below = (stir.deep - stir.tall).max(0.0);
        (-1.5 * below / stir.half[0].min(stir.half[1]).max(0.1)).exp()
    };
    let speed = gone.hypot(now.deep - last.deep) / run * felt(now);
    let place = |at: [f32; 2], stir: &Stir| [at[0], at[1], stir.right[0], stir.right[1]];
    let size = |stir: &Stir| {
        [
            stir.half[0],
            stir.half[1],
            stir.deep.clamp(0.0, stir.tall) * felt(stir),
            speed,
        ]
    };
    Some(PackedStir {
        place: place(now.at, now),
        size: size(now),
        place_before: place(from, last),
        size_before: size(last),
    })
}

impl Card {
    fn new(device: &wgpu::Device) -> Self {
        use wgpu::BindingResource::{Sampler, TextureView};
        let array = wgpu::TextureViewDimension::D2Array;
        let read = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: array,
            multisampled: false,
        };
        let write = wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: SHOWN,
            view_dimension: array,
        };
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let types = [
            buffer(wgpu::BufferBindingType::Uniform),
            buffer(wgpu::BufferBindingType::Storage { read_only: false }),
            read,
            wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            write,
        ];
        let compute = wgpu::ShaderStages::COMPUTE;
        let moving = layout(device, "wakes", compute, &types);
        let halving = layout(device, "smaller wakes", compute, &[read, write]);
        let make = |module: &wgpu::ShaderModule, layout: &wgpu::BindGroupLayout, entry: &str| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(entry),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let [run, smaller] =
            ["wakes", "smaller wakes"].map(|name| module(device, Sampling::One, name));
        let moves = ["cs_along", "cs_across", "cs_back", "cs_shown"];

        let squares = CELL_M.len() as u32;
        let step = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wakes"),
            size: size_of::<Step>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let state = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wakes"),
            size: u64::from(CELLS * CELLS * squares) * 8,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let shown = [0, 1].map(|_| {
            device.create_texture(&wgpu::TextureDescriptor {
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
                ..texture("wakes", extent(CELLS, CELLS, squares * 2), SHOWN, LEVELS)
            })
        });
        let views = shown
            .each_ref()
            .map(|of| of.create_view(&Default::default()));
        let levels = shown.each_ref().map(|of| {
            let level = |level| {
                of.create_view(&wgpu::TextureViewDescriptor {
                    base_mip_level: level,
                    mip_level_count: Some(1),
                    ..Default::default()
                })
            };
            (0..LEVELS).map(level).collect::<Vec<_>>()
        });
        let repeated = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("wakes"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let turn = |now: usize| {
            let all = [
                step.as_entire_binding(),
                state.as_entire_binding(),
                TextureView(&views[1 - now]),
                Sampler(&repeated),
                TextureView(&levels[now][0]),
            ];
            bind(device, "wakes", &moving, &all)
        };
        let halves = levels.each_ref().map(|levels| {
            let pairs = levels.windows(2);
            let groups = pairs.map(|pair| {
                bind(
                    device,
                    "smaller wakes",
                    &halving,
                    &[TextureView(&pair[0]), TextureView(&pair[1])],
                )
            });
            groups.collect()
        });
        let turns = [turn(0), turn(1)];
        Self {
            step,
            turns,
            halves,
            views,
            repeated,
            moves: moves.map(|entry| make(&run, &moving, entry)),
            halve: make(&smaller, &halving, "cs_halve"),
        }
    }
}

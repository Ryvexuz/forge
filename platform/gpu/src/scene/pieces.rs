//! Large models, drawn as fine as each piece of them has to be. The graphics card finds out which
//! pieces a view shows and how coarse each may be, and writes a list of their triangles that is then
//! drawn in one go, see `pieces.wgsl`. The pieces themselves come from [`super::levels`].
use super::Rows;
use super::levels::{Cut, CutPart, Sight};
use super::model::stretch;
use super::models::Drawn;
use super::pipelines::layout;
use super::quick::Quick;
use super::renderer::{Stream, bind};
use super::timing::{Part, Stamps};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, cast_slice};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

/// How many triangles all lists of a picture have together. With more, everything in them becomes
/// coarser.
const MOST: u32 = 4 << 20;
/// Pieces that one group of threads looks at.
const HANDFUL: u32 = 64;
/// There may be no more groups of threads at once.
const GROUPS: usize = 65_535;
/// As in pieces.wgsl: numbers for each list, those after the last, and those for each errand.
const ROOM: u64 = 5;
const AFTER: u64 = 3;
const COPIES: u64 = 7;
/// Bytes of a list for an indirect draw.
const LIST: u64 = 20;

/// A part of a placed model in one of the views, as in pieces.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Job {
    rows: Rows,
    planes: [[f32; 4]; 6],
    eye: [f32; 3],
    allowed: f32,
    first: u32,
    count: u32,
    draw: u32,
    stretch: f32,
}

/// What is done at once for one model, as in pieces.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Errand {
    /// Where its handfuls start, and those that it has chosen.
    first: u32,
    listed: u32,
    at: u32,
    errands: u32,
    draws: u32,
    most: u32,
    shown: u32,
    room: u32,
    hides: u32,
    /// They start at multiples of 256 bytes.
    pad: [u32; 55],
}

/// As in pieces.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Packed {
    around: [f32; 4],
    own: [f32; 4],
    next: [f32; 4],
    errors: [f32; 2],
    range: [u32; 2],
}

/// What a list is for: all that is within these planes, or only what stands still or does not.
pub(super) struct Sought {
    pub planes: [[f32; 4]; 6],
    pub still: Option<bool>,
}

/// The pieces of a model on the card.
pub(super) struct Fine {
    pub parts: Vec<CutPart>,
    group: wgpu::BindGroup,
}

/// How a piece is written to the card, for all of them.
pub(super) fn packed(cut: &Cut) -> Vec<u8> {
    let sphere = |[x, y, z]: [f32; 3], r: f32| [x, y, z, r];
    let all = cut.pieces.iter().map(|p| Packed {
        around: sphere(p.center, p.radius),
        own: sphere(p.own.center, p.own.radius),
        next: sphere(p.next.center, p.next.radius),
        // Numbers much larger than that would not stay finite.
        errors: [p.own.error, p.next.error].map(|e| e.min(1e15)),
        range: [p.first, p.count],
    });
    let all: Vec<Packed> = all.collect();
    cast_slice(&all).to_vec()
}

struct Pipelines {
    count: wgpu::ComputePipeline,
    place: wgpu::ComputePipeline,
    choose: wgpu::ComputePipeline,
    share: wgpu::ComputePipeline,
    reveal: wgpu::ComputePipeline,
    join: wgpu::ComputePipeline,
    copy: wgpu::ComputePipeline,
}

/// What the lists are written to. Made anew when one of them is too small.
struct Room {
    counts: wgpu::Buffer,
    draws: wgpu::Buffer,
    chosen: wgpu::Buffer,
    indices: wgpu::Buffer,
}

const FREE: u8 = 0;
const PENDING: u8 = 1;
const READY: u8 = 2;

/// Reads back how much was drawn, without waiting for it.
struct Told {
    buffer: wgpu::Buffer,
    state: Arc<AtomicU8>,
}

pub(super) struct Pieces {
    job_layout: wgpu::BindGroupLayout,
    model_layout: wgpu::BindGroupLayout,
    choosing_layout: wgpu::BindGroupLayout,
    copying_layout: wgpu::BindGroupLayout,
    source: String,
    /// Made when there is something to draw.
    pipelines: Option<Pipelines>,
    jobs: Stream,
    /// Which job each group of threads works for, and where its pieces start.
    handfuls: Stream,
    errands: Stream,
    room: Option<Room>,
    told: Told,
    /// Triangles that the last picture of which it is known had from the lists. Those for shadows are
    /// not among them.
    pub triangles: u64,
    /// And how many it would have had from them but for what stands before them.
    pub hidden: u64,
    /// Which list has a part of a placed model, in one of the views.
    lists: Quick<(usize, u32, u32), u32>,
    /// What there is to do for this picture: the model, and how many groups of threads that takes.
    todo: Vec<(u32, u32)>,
    /// What the last picture hides waits for this one.
    pub hides: bool,
    groups: Option<[wgpu::BindGroup; 3]>,
}

/// How large a buffer is made for this much.
fn roomy(size: u64) -> u64 {
    size.next_power_of_two().max(4096)
}

impl Pieces {
    pub(super) fn new(
        device: &wgpu::Device,
        model_layout: wgpu::BindGroupLayout,
        source: String,
    ) -> Self {
        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: wgpu::BufferSize::new(size_of::<Errand>() as u64),
        };
        let compute = wgpu::ShaderStages::COMPUTE;
        let written = storage(false);
        let copying =
            [(4, storage(true)), (5, written), (6, storage(true))].map(|(binding, ty)| {
                wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: compute,
                    ty,
                    count: None,
                }
            });
        Self {
            job_layout: layout(
                device,
                "piece jobs",
                compute,
                &[uniform, storage(true), storage(true)],
            ),
            model_layout,
            choosing_layout: layout(
                device,
                "pieces chosen",
                compute,
                &[written, written, written, storage(true)],
            ),
            copying_layout: device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("pieces copied"),
                entries: &copying,
            }),
            source,
            pipelines: None,
            jobs: Stream::new("piece jobs"),
            handfuls: Stream::new("piece handfuls"),
            errands: Stream::uniform("piece errands"),
            room: None,
            told: Told {
                buffer: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("pieces told"),
                    size: 8,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                state: Arc::new(AtomicU8::new(FREE)),
            },
            triangles: 0,
            hidden: 0,
            lists: Quick::default(),
            todo: Vec::new(),
            hides: false,
            groups: None,
        }
    }

    fn compile(&self, device: &wgpu::Device) -> Pipelines {
        let module = super::pipelines::trusted(
            device,
            wgpu::ShaderModuleDescriptor {
                label: Some("pieces"),
                source: wgpu::ShaderSource::Wgsl(self.source.as_str().into()),
            },
        );
        let pipeline = |entry, own: &wgpu::BindGroupLayout| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(entry),
                bind_group_layouts: &[Some(&self.job_layout), Some(&self.model_layout), Some(own)],
                immediate_size: 0,
            });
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
        Pipelines {
            count: pipeline("cs_count", &self.choosing_layout),
            place: pipeline("cs_place", &self.choosing_layout),
            choose: pipeline("cs_choose", &self.choosing_layout),
            share: pipeline("cs_share", &self.choosing_layout),
            reveal: pipeline("cs_reveal", &self.choosing_layout),
            join: pipeline("cs_join", &self.choosing_layout),
            copy: pipeline("cs_copy", &self.copying_layout),
        }
    }

    /// Which list to draw for one of the views, if this is drawn from one.
    pub(super) fn list(&self, view: usize, drawn: &Drawn) -> Option<u32> {
        let key = (view, drawn.of, drawn.part());
        (drawn.fine)
            .then(|| self.lists.get(&key).copied())
            .flatten()
    }

    /// Starts anew. `parts` are those of the placed models, and `views` the planes around what each of
    /// them shows. `far` is how far things are in the last one, if what is behind them is left out. `find` has
    /// the pieces of the model in a slot.
    pub(super) fn plan<'a>(
        &mut self,
        ctx: &GpuContext,
        sight: &Sight,
        parts: &[Drawn],
        views: &[Sought],
        (far, hides): (&wgpu::Buffer, bool),
        find: impl Fn(u32) -> Option<&'a Fine>,
    ) {
        self.collect();
        self.hides = hides;
        self.lists.clear();
        self.todo.clear();
        self.groups = None;
        let Some(allowed) = sight.slope() else {
            (self.triangles, self.hidden) = (0, 0);
            return;
        };
        let mut most = 0_u64;
        let mut jobs: Vec<(u32, Job)> = Vec::new();
        for (view, Sought { planes, still }) in views.iter().enumerate() {
            let wanted = |d: &&Drawn| d.fine && still.is_none_or(|still| d.still == still);
            for d in parts.iter().filter(wanted) {
                let ([x, y, z], radius) = (d.center, d.radius);
                let out = |p: &[f32; 4]| p[0] * x + p[1] * y + p[2] * z + p[3] < -radius;
                let Some(part) = find(d.slot()).map(|fine| &fine.parts[d.part() as usize]) else {
                    continue;
                };
                if planes.iter().any(out) {
                    continue;
                }
                let draw = self.lists.len() as u32;
                self.lists.insert((view, d.of, d.part()), draw);
                let transform = d.transform();
                let stretch = stretch(&transform).max(1e-9);
                most += u64::from(part.most(sight.allows((d.center, d.radius)) / stretch));
                let job = Job {
                    rows: transform,
                    planes: *planes,
                    eye: sight.eye(),
                    allowed,
                    first: part.pieces.start,
                    count: part.pieces.end - part.pieces.start,
                    draw,
                    stretch,
                };
                jobs.push((d.slot(), job));
            }
        }
        // The card waits for the end of each errand, so there is one for all that a model has to do.
        jobs.sort_by_key(|(slot, _)| *slot);
        let mut handfuls: Vec<[u32; 2]> = Vec::new();
        let mut errands: Vec<Errand> = Vec::new();
        for (i, (slot, job)) in (0..).zip(&jobs) {
            for first in (0..job.count).step_by(HANDFUL as usize) {
                match self.todo.last_mut() {
                    Some((last, count)) if last == slot && (*count as usize) < GROUPS => {
                        *count += 1
                    }
                    _ => {
                        self.todo.push((*slot, 1));
                        errands.push(Errand {
                            first: handfuls.len() as u32,
                            listed: 2 * handfuls.len() as u32 * HANDFUL,
                            at: errands.len() as u32,
                            ..Zeroable::zeroed()
                        });
                    }
                }
                handfuls.push([i, first]);
            }
        }
        if self.todo.is_empty() {
            (self.triangles, self.hidden) = (0, 0);
            return;
        }
        let most = most.min(u64::from(3 * MOST));
        let draws = self.lists.len() as u32;
        let shown = self.lists.keys().filter(|(view, ..)| *view == 0).count() as u32;
        let count = errands.len() as u32;
        for (errand, (_, groups)) in errands.iter_mut().zip(&self.todo) {
            (errand.room, errand.hides) = (groups * HANDFUL, u32::from(hides));
            (errand.errands, errand.draws) = (count, draws);
            (errand.most, errand.shown) = (most as u32, shown);
        }
        let jobs: Vec<Job> = jobs.into_iter().map(|(_, job)| job).collect();
        self.jobs.write(ctx, &jobs);
        self.handfuls.write(ctx, &handfuls);
        self.errands.write(ctx, &errands);
        // Each may be chosen or wait.
        let listed = 2 * handfuls.len() as u64 * u64::from(HANDFUL);
        let sizes = [u64::from(draws), u64::from(count), listed, most];
        self.make_room(ctx, sizes, far);
    }

    /// Has room for so many lists, errands, pieces and indices.
    fn make_room(
        &mut self,
        ctx: &GpuContext,
        [draws, errands, listed, most]: [u64; 4],
        far: &wgpu::Buffer,
    ) {
        use wgpu::BufferUsages as Usage;
        let device = &ctx.device;
        let old = self.room.take();
        let make = |label, old: Option<wgpu::Buffer>, size: u64, usage| {
            old.filter(|old| old.size() >= size).unwrap_or_else(|| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: roomy(size),
                    usage: usage | Usage::STORAGE,
                    mapped_at_creation: false,
                })
            })
        };
        let [a, b, c, d] = old.map_or([const { None }; 4], |old| {
            [old.counts, old.draws, old.chosen, old.indices].map(Some)
        });
        let numbers = draws * ROOM + AFTER + errands * COPIES;
        let counted = Usage::INDIRECT | Usage::COPY_DST | Usage::COPY_SRC;
        let room = Room {
            counts: make("piece counts", a, numbers * 4, counted),
            draws: make("piece draws", b, 2 * draws * LIST, Usage::INDIRECT),
            chosen: make("pieces chosen", c, listed * 8, Usage::empty()),
            indices: make("piece indices", d, most * 4, Usage::INDEX),
        };
        let all = [&room.counts, &room.draws, &room.chosen, far];
        let choosing = all.map(wgpu::Buffer::as_entire_binding);
        let of = |stream: &'_ Stream| stream.buffer.clone().expect("there is something to do");
        let (errands, jobs, handfuls) = (of(&self.errands), of(&self.jobs), of(&self.handfuls));
        let one = wgpu::BufferBinding {
            buffer: &errands,
            offset: 0,
            size: wgpu::BufferSize::new(size_of::<Errand>() as u64),
        };
        let copying =
            [(4, &room.chosen), (5, &room.indices), (6, &room.counts)].map(|(binding, buffer)| {
                wgpu::BindGroupEntry {
                    binding,
                    resource: buffer.as_entire_binding(),
                }
            });
        self.groups = Some([
            bind(
                device,
                "piece jobs",
                &self.job_layout,
                &[
                    wgpu::BindingResource::Buffer(one),
                    jobs.as_entire_binding(),
                    handfuls.as_entire_binding(),
                ],
            ),
            bind(device, "pieces chosen", &self.choosing_layout, &choosing),
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pieces copied"),
                layout: &self.copying_layout,
                entries: &copying,
            }),
        ]);
        self.room = Some(room);
        if self.pipelines.is_none() {
            self.pipelines = Some(self.compile(device));
        }
    }

    /// Writes the lists. `find` as in [`Self::plan`].
    pub(super) fn run<'a>(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        stamps: Stamps,
        find: impl Fn(u32) -> Option<&'a Fine>,
    ) {
        let (Some([job, choosing, copying]), Some(room), Some(pipelines)) =
            (&self.groups, &self.room, &self.pipelines)
        else {
            return;
        };
        encoder.clear_buffer(&room.counts, 0, None);
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("pieces"),
            timestamp_writes: stamps.compute(Part::Pieces),
        });
        let each = |pass: &mut wgpu::ComputePass,
                    one: &dyn Fn(&mut wgpu::ComputePass, u32, u32)| {
            self.each(pass, job, &find, one);
        };
        pass.set_bind_group(2, choosing, &[]);
        pass.set_pipeline(&pipelines.count);
        each(&mut pass, &|pass, _, groups| {
            pass.dispatch_workgroups(groups, 1, 1)
        });
        pass.set_pipeline(&pipelines.place);
        pass.dispatch_workgroups(1, 1, 1);
        pass.set_pipeline(&pipelines.choose);
        each(&mut pass, &|pass, _, groups| {
            pass.dispatch_workgroups(groups, 1, 1)
        });
        pass.set_pipeline(&pipelines.share);
        pass.dispatch_workgroups(1, 1, 1);
        pass.set_bind_group(2, copying, &[]);
        pass.set_pipeline(&pipelines.copy);
        each(&mut pass, &|pass, i, _| {
            pass.dispatch_workgroups_indirect(&room.counts, self.numbers(i));
        });
        drop(pass);
        if !self.hides {
            self.tell(encoder);
        }
    }

    /// Adds to the lists for the picture what the last one hides and this one does not.
    pub(super) fn reveal<'a>(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        stamps: Stamps,
        find: impl Fn(u32) -> Option<&'a Fine>,
    ) {
        let (Some([job, choosing, copying]), Some(room), Some(pipelines), true) =
            (&self.groups, &self.room, &self.pipelines, self.hides)
        else {
            return;
        };
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("pieces revealed"),
            timestamp_writes: stamps.compute(Part::Hidden),
        });
        pass.set_bind_group(2, choosing, &[]);
        pass.set_pipeline(&pipelines.reveal);
        self.each(&mut pass, job, &find, &|pass, _, groups| {
            pass.dispatch_workgroups(groups, 1, 1);
        });
        pass.set_pipeline(&pipelines.join);
        pass.dispatch_workgroups(1, 1, 1);
        pass.set_bind_group(2, copying, &[]);
        pass.set_pipeline(&pipelines.copy);
        self.each(&mut pass, job, &find, &|pass, i, _| {
            pass.dispatch_workgroups_indirect(&room.counts, self.numbers(i));
        });
        drop(pass);
        self.tell(encoder);
    }

    /// Does something for each errand, with its number and how many groups of threads it takes.
    fn each<'a>(
        &self,
        pass: &mut wgpu::ComputePass,
        job: &wgpu::BindGroup,
        find: &impl Fn(u32) -> Option<&'a Fine>,
        one: &dyn Fn(&mut wgpu::ComputePass, u32, u32),
    ) {
        for (i, (slot, groups)) in (0..).zip(&self.todo) {
            if let Some(fine) = find(*slot) {
                pass.set_bind_group(0, job, &[i * size_of::<Errand>() as u32]);
                pass.set_bind_group(1, &fine.group, &[]);
                one(pass, i, *groups);
            }
        }
    }

    /// Where the numbers of an errand are, in bytes.
    fn numbers(&self, errand: u32) -> u64 {
        (self.lists.len() as u64 * ROOM + AFTER + u64::from(errand) * COPIES) * 4
    }

    fn tell(&self, encoder: &mut wgpu::CommandEncoder) {
        if let (Some(room), FREE) = (&self.room, self.told.state.load(Ordering::Acquire)) {
            let at = (self.lists.len() as u64 * ROOM + 1) * 4;
            encoder.copy_buffer_to_buffer(&room.counts, at, &self.told.buffer, 0, 8);
        }
    }

    /// The commands of [`Self::run`] are on their way.
    pub(super) fn submitted(&self) {
        if self.groups.is_none() || self.told.state.load(Ordering::Acquire) != FREE {
            return;
        }
        self.told.state.store(PENDING, Ordering::Release);
        let state = self.told.state.clone();
        let slice = self.told.buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, move |result| {
            // A failed map means the device is gone.
            if result.is_ok() {
                state.store(READY, Ordering::Release);
            }
        });
    }

    fn collect(&mut self) {
        if self.told.state.load(Ordering::Acquire) != READY {
            return;
        }
        if let Ok(bytes) = self.told.buffer.slice(..).get_mapped_range() {
            let counts = cast_slice::<u8, u32>(&bytes);
            self.triangles = u64::from(counts[0] / 3);
            self.hidden = u64::from(counts[1] / 3);
        }
        self.told.buffer.unmap();
        self.told.state.store(FREE, Ordering::Release);
    }

    /// Draws one of the lists, or only what [`Self::reveal`] has added to it. The vertices and the pipeline
    /// must be set.
    pub(super) fn draw(&self, pass: &mut wgpu::RenderPass, list: u32, revealed: bool) {
        if let Some(room) = &self.room {
            let list = u64::from(list) + if revealed { self.lists.len() as u64 } else { 0 };
            pass.set_index_buffer(room.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed_indirect(&room.draws, list * LIST);
        }
    }
}

const fn storage(read_only: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Storage { read_only },
        has_dynamic_offset: false,
        min_binding_size: None,
    }
}

/// What [`Fine`] is bound with.
pub(super) fn model_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let types = [storage(true); 2];
    layout(device, "pieces", wgpu::ShaderStages::COMPUTE, &types)
}

impl Fine {
    pub(super) fn new(
        (device, layout): (&wgpu::Device, &wgpu::BindGroupLayout),
        parts: Vec<CutPart>,
        [pieces, indices]: [&wgpu::Buffer; 2],
    ) -> Self {
        let both = [pieces, indices].map(wgpu::Buffer::as_entire_binding);
        Self {
            parts,
            group: bind(device, "pieces", layout, &both),
        }
    }
}

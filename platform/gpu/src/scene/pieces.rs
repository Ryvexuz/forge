//! Large models, drawn as fine as each piece of them has to be. The graphics card finds out which
//! pieces a view shows and how coarse each may be, and writes a list of their triangles that is then
//! drawn in one go, see `pieces.wgsl`. The pieces themselves come from [`super::levels`].
use super::Rows;
use super::levels::{Cut, CutPart, Sight};
use super::model::stretch;
use super::models::Drawn;
use super::pipelines::layout;
use super::renderer::{Stream, bind};
use super::timing::{Part, Stamps};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, cast_slice};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

/// How many triangles all lists of a picture have together. With more, everything in them becomes
/// coarser.
const MOST: u32 = 4 << 20;
/// Pieces that one job looks at. Each that it chooses takes a group of threads to copy, and there may be
/// no more of those.
const JOB: u32 = 65_535;
/// As in pieces.wgsl: numbers for each list, and those after the last.
const ROOM: u64 = 5;
/// Bytes of a list for an indirect draw, and of a job for an indirect dispatch.
const LIST: u64 = 20;
const GROUPS: u64 = 12;

/// As in pieces.wgsl.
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
    listed: u32,
    job: u32,
    draws: u32,
    most: u32,
    stretch: f32,
    shown: u32,
    /// Jobs start at multiples of 256 bytes.
    pad: [u32; 15],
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
    copy: wgpu::ComputePipeline,
}

/// What the lists are written to. Made anew when one of them is too small.
struct Room {
    counts: wgpu::Buffer,
    draws: wgpu::Buffer,
    groups: wgpu::Buffer,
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
    room: Option<Room>,
    told: Told,
    /// Triangles that the last picture of which it is known had from the lists. Those for shadows are
    /// not among them.
    pub triangles: u64,
    /// Which list has a part of a placed model, in one of the views.
    lists: HashMap<(usize, u32, u32), u32>,
    /// What there is to do for this picture, and the model of each.
    todo: Vec<(Job, u32)>,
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
            min_binding_size: wgpu::BufferSize::new(size_of::<Job>() as u64),
        };
        let compute = wgpu::ShaderStages::COMPUTE;
        let written = storage(false);
        let copying =
            [(4, storage(true)), (5, written)].map(|(binding, ty)| wgpu::BindGroupLayoutEntry {
                binding,
                visibility: compute,
                ty,
                count: None,
            });
        Self {
            job_layout: layout(device, "piece job", compute, &[uniform]),
            model_layout,
            choosing_layout: layout(device, "pieces chosen", compute, &[written; 4]),
            copying_layout: device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("pieces copied"),
                entries: &copying,
            }),
            source,
            pipelines: None,
            jobs: Stream::uniform("piece jobs"),
            room: None,
            told: Told {
                buffer: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("pieces told"),
                    size: 4,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                state: Arc::new(AtomicU8::new(FREE)),
            },
            triangles: 0,
            lists: HashMap::new(),
            todo: Vec::new(),
            groups: None,
        }
    }

    fn compile(&self, device: &wgpu::Device) -> Pipelines {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pieces"),
            source: wgpu::ShaderSource::Wgsl(self.source.as_str().into()),
        });
        let pipeline = |entry, own: &wgpu::BindGroupLayout| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(entry),
                bind_group_layouts: &[Some(&self.job_layout), Some(&self.model_layout), Some(own)],
                immediate_size: 0,
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Pipelines {
            count: pipeline("cs_count", &self.choosing_layout),
            place: pipeline("cs_place", &self.choosing_layout),
            choose: pipeline("cs_choose", &self.choosing_layout),
            copy: pipeline("cs_copy", &self.copying_layout),
        }
    }

    /// Which list to draw for one of the views, if this is drawn from one.
    pub(super) fn list(&self, view: usize, drawn: &Drawn) -> Option<u32> {
        let key = (view, drawn.of, drawn.part());
        self.lists.get(&key).copied().filter(|_| drawn.fine)
    }

    /// Starts anew. `parts` are those of the placed models, and `views` the planes around what each of
    /// them shows. `find` has the pieces of the model in a slot.
    pub(super) fn plan<'a>(
        &mut self,
        ctx: &GpuContext,
        sight: &Sight,
        parts: &[Drawn],
        views: &[Sought],
        find: impl Fn(u32) -> Option<&'a Fine>,
    ) {
        self.collect();
        self.lists.clear();
        self.todo.clear();
        self.groups = None;
        let Some(allowed) = sight.slope() else {
            self.triangles = 0;
            return;
        };
        let (mut listed, mut most) = (0, 0_u64);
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
                for first in part.pieces.clone().step_by(JOB as usize) {
                    let count = (part.pieces.end - first).min(JOB);
                    let job = Job {
                        rows: transform,
                        planes: *planes,
                        eye: sight.eye(),
                        allowed,
                        first,
                        count,
                        draw,
                        listed,
                        job: self.todo.len() as u32,
                        draws: 0,
                        most: 0,
                        stretch,
                        shown: 0,
                        pad: [0; 15],
                    };
                    listed += count;
                    self.todo.push((job, d.slot()));
                }
            }
        }
        if self.todo.is_empty() {
            self.triangles = 0;
            return;
        }
        let most = most.min(u64::from(3 * MOST));
        let draws = self.lists.len() as u32;
        let shown = self.lists.keys().filter(|(view, ..)| *view == 0).count() as u32;
        for (job, _) in &mut self.todo {
            (job.draws, job.most, job.shown) = (draws, most as u32, shown);
        }
        let jobs: Vec<Job> = self.todo.iter().map(|(job, _)| *job).collect();
        self.jobs.write(ctx, &jobs);
        self.make_room(
            ctx,
            [u64::from(draws), jobs.len() as u64, u64::from(listed), most],
        );
    }

    /// Has room for so many lists, jobs, pieces and indices.
    fn make_room(&mut self, ctx: &GpuContext, [draws, jobs, listed, most]: [u64; 4]) {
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
        let [a, b, c, d, e] = old.map_or([const { None }; 5], |old| {
            [old.counts, old.draws, old.groups, old.chosen, old.indices].map(Some)
        });
        let copied = Usage::COPY_DST | Usage::COPY_SRC;
        let room = Room {
            counts: make("piece counts", a, (draws * ROOM + 2) * 4, copied),
            draws: make("piece draws", b, draws * LIST, Usage::INDIRECT),
            groups: make(
                "piece groups",
                c,
                jobs * GROUPS,
                Usage::INDIRECT | Usage::COPY_DST,
            ),
            chosen: make("pieces chosen", d, listed * 8, Usage::empty()),
            indices: make("piece indices", e, most * 4, Usage::INDEX),
        };
        let groups: Vec<[u32; 3]> = vec![[0, 1, 1]; jobs as usize];
        ctx.queue.write_buffer(&room.groups, 0, cast_slice(&groups));
        let all = [&room.counts, &room.draws, &room.groups, &room.chosen];
        let choosing = all.map(wgpu::Buffer::as_entire_binding);
        let one = wgpu::BufferBinding {
            buffer: self.jobs.buffer.as_ref().expect("there are jobs"),
            offset: 0,
            size: wgpu::BufferSize::new(size_of::<Job>() as u64),
        };
        let copying =
            [(4, &room.chosen), (5, &room.indices)].map(|(binding, buffer)| wgpu::BindGroupEntry {
                binding,
                resource: buffer.as_entire_binding(),
            });
        self.groups = Some([
            bind(
                device,
                "piece job",
                &self.job_layout,
                &[wgpu::BindingResource::Buffer(one)],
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
        let each = |pass: &mut wgpu::ComputePass, one: &dyn Fn(&mut wgpu::ComputePass, &Job)| {
            for (i, (todo, slot)) in (0..).zip(&self.todo) {
                if let Some(fine) = find(*slot) {
                    pass.set_bind_group(0, job, &[i * size_of::<Job>() as u32]);
                    pass.set_bind_group(1, &fine.group, &[]);
                    one(pass, todo);
                }
            }
        };
        pass.set_bind_group(2, choosing, &[]);
        pass.set_pipeline(&pipelines.count);
        each(&mut pass, &|pass, job| {
            pass.dispatch_workgroups(job.count.div_ceil(64), 1, 1);
        });
        pass.set_pipeline(&pipelines.place);
        pass.dispatch_workgroups(1, 1, 1);
        pass.set_pipeline(&pipelines.choose);
        each(&mut pass, &|pass, job| {
            pass.dispatch_workgroups(job.count.div_ceil(64), 1, 1);
        });
        pass.set_bind_group(2, copying, &[]);
        pass.set_pipeline(&pipelines.copy);
        each(&mut pass, &|pass, job| {
            pass.dispatch_workgroups_indirect(&room.groups, u64::from(job.job) * GROUPS);
        });
        drop(pass);
        if self.told.state.load(Ordering::Acquire) == FREE {
            let at = (self.lists.len() as u64 * ROOM + 1) * 4;
            encoder.copy_buffer_to_buffer(&room.counts, at, &self.told.buffer, 0, 4);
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
            let count = cast_slice::<u8, u32>(&bytes)[0];
            self.triangles = u64::from(count / 3);
        }
        self.told.buffer.unmap();
        self.told.state.store(FREE, Ordering::Release);
    }

    /// Draws one of the lists. The vertices and the pipeline must be set.
    pub(super) fn draw(&self, pass: &mut wgpu::RenderPass, list: u32) {
        if let Some(room) = &self.room {
            pass.set_index_buffer(room.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed_indirect(&room.draws, u64::from(list) * LIST);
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

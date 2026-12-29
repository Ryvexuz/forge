//! What stands wholly behind other things is not drawn.
//!
//! The graphics card keeps how far away the furthest thing in each square of the last picture is, for
//! squares of 4 by 4 pixels and for ever larger ones. What is nearer than that in all of its squares may be
//! seen, and goes to the pass for depth. From the depth that gives, the squares are made anew, and what was
//! left out is held against them once more, so nothing is missing when the eye or something else has moved.
//! After that the lit pass draws only what these squares do not hide.
//!
//! Pieces of large models are chosen one by one in the same way, see [`super::pieces`], and so are the
//! copies of all other models.
use super::models::{Drawn, ModelBatch, Placement};
use super::pipelines::{Sampling, source};
use super::renderer::Stream;
use super::timing::{Part, Stamps};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, bytes_of, cast_slice};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

/// With fewer triangles than this in the picture nobody looks for what is hidden.
pub(super) const WORTH: u64 = 200_000;
/// Finding out what is hidden takes as long as to draw about so many. With less to leave out it rests for
/// some pictures before it has another look.
const PAYS: u64 = 100_000;
const RESTS: u32 = 120;
/// As in behind.wgsl: numbers before the first square.
const HEAD: u32 = 40;
/// Most sizes of squares.
const LEVELS: usize = 14;
/// Numbers of an indirect draw, and bytes.
const LIST: usize = 5;
pub(super) const LIST_BYTES: u64 = 20;
/// Uniforms of which one is chosen start at multiples of this.
const STEP: u64 = 256;

/// As in hidden.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Look {
    matrix: [f32; 16],
    size: [f32; 2],
    levels: f32,
    pad: f32,
    starts: [f32; 16],
    /// Gives how far away a place is along the view.
    away: [f32; 4],
}

/// As in hidden.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Level {
    from: u32,
    to: u32,
    from_size: [u32; 2],
    to_size: [u32; 2],
    pad: [u32; 58],
}

/// As in hidden.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Thing {
    center: [f32; 3],
    list: u32,
    half: [f32; 3],
    first: u32,
    place: u32,
    seen: u32,
    pad: [u32; 2],
}

/// The copies of a batch that are drawn.
#[derive(Clone, Copy)]
pub(super) struct Gate {
    /// How many there are.
    pub list: u32,
    /// Where they are.
    pub first: u32,
}

/// What batches with a [`Gate`] are drawn from.
#[derive(Clone, Copy)]
pub(super) struct Lists<'a> {
    pub lists: &'a wgpu::Buffer,
    pub shown: &'a wgpu::Buffer,
    /// How much further those are that were wrongly left out of the pass for depth.
    pub revealed: Gate,
}

/// Where the squares of every size are, for a picture of `size` points.
fn levels((width, height): (u32, u32)) -> Vec<Level> {
    let mut from = Level {
        to_size: [width, height],
        ..Zeroable::zeroed()
    };
    let mut start = HEAD;
    let mut out = Vec::new();
    for _ in 0..LEVELS {
        let level = Level {
            from: from.to,
            to: start,
            from_size: from.to_size,
            to_size: from.to_size.map(|side| side.div_ceil(2)),
            pad: [0; 58],
        };
        start += level.to_size[0] * level.to_size[1];
        out.push(level);
        from = level;
        if level.to_size == [1, 1] {
            break;
        }
    }
    out
}

const fn uniform(dynamic: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Uniform,
        has_dynamic_offset: dynamic,
        min_binding_size: None,
    }
}

const fn storage(read_only: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Storage { read_only },
        has_dynamic_offset: false,
        min_binding_size: None,
    }
}

fn layout(
    device: &wgpu::Device,
    label: &str,
    entries: &[(u32, wgpu::BindingType)],
) -> wgpu::BindGroupLayout {
    let entries: Vec<_> = entries
        .iter()
        .map(|&(binding, ty)| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty,
            count: None,
        })
        .collect();
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &entries,
    })
}

fn group(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::BindGroupLayout,
    entries: &[(u32, wgpu::BindingResource)],
) -> wgpu::BindGroup {
    let entries: Vec<_> = entries
        .iter()
        .map(|(binding, resource)| wgpu::BindGroupEntry {
            binding: *binding,
            resource: resource.clone(),
        })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &entries,
    })
}

/// How far away the furthest things in a picture are. Goes with a picture of one size.
pub(super) struct Far {
    pub buffer: wgpu::Buffer,
    look: wgpu::Buffer,
    levels: Vec<Level>,
    size: (u32, u32),
    made_from: wgpu::BindGroup,
    picture: wgpu::BindGroup,
}

struct Pipelines {
    head: wgpu::ComputePipeline,
    first: wgpu::ComputePipeline,
    next: wgpu::ComputePipeline,
    before: wgpu::ComputePipeline,
    after: wgpu::ComputePipeline,
}

const FREE: u8 = 0;
const PENDING: u8 = 1;
const READY: u8 = 2;

pub(super) struct Hiding {
    making: wgpu::BindGroupLayout,
    pictures: wgpu::BindGroupLayout,
    asking: wgpu::BindGroupLayout,
    pipelines: Option<Pipelines>,
    /// For what is not hidden from anything.
    pub nothing: wgpu::Buffer,
    /// Where things are, those for the pass for depth first.
    all: Vec<Thing>,
    deep: usize,
    /// The lists of both passes.
    drawn: Vec<[u32; LIST]>,
    deep_lists: usize,
    things: Stream,
    counts: Stream,
    lists: Stream,
    shown: Option<wgpu::Buffer>,
    asked: Option<wgpu::BindGroup>,
    told: wgpu::Buffer,
    state: Arc<AtomicU8>,
    /// Triangles that were left out of the last picture of which it is known, without those of pieces.
    pub left_out: u64,
    /// How many pictures go by until it has another look.
    rests: u32,
    /// Whether it has told since then what was left out.
    knows: bool,
}

impl Hiding {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let picture = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let buffer = |label, size, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        use wgpu::BufferUsages as Usage;
        Self {
            making: layout(
                device,
                "how far it is",
                &[(0, uniform(false)), (1, uniform(true)), (2, storage(false))],
            ),
            pictures: layout(device, "distance", &[(0, picture)]),
            asking: layout(
                device,
                "what is hidden",
                &[
                    (3, storage(true)),
                    (4, uniform(false)),
                    (5, storage(false)),
                    (6, storage(false)),
                    (7, storage(true)),
                    (8, storage(false)),
                ],
            ),
            pipelines: None,
            nothing: buffer("nothing far", u64::from(HEAD) * 4, Usage::STORAGE),
            all: Vec::new(),
            deep: 0,
            drawn: Vec::new(),
            deep_lists: 0,
            things: Stream::new("things that may be hidden"),
            counts: Stream::uniform("how many may be hidden"),
            lists: Stream::indirect("lists of what is seen"),
            shown: None,
            asked: None,
            told: buffer("hidden told", 4, Usage::MAP_READ | Usage::COPY_DST),
            state: Arc::new(AtomicU8::new(FREE)),
            left_out: 0,
            rests: 0,
            knows: false,
        }
    }

    /// For pictures of which `distance` has every other point in each direction. Nothing is known until the
    /// first is drawn.
    pub(super) fn far(
        &self,
        device: &wgpu::Device,
        size: (u32, u32),
        distance: &wgpu::TextureView,
    ) -> Far {
        use wgpu::BufferUsages as Usage;
        let levels = levels(size);
        let last = levels.last().expect("there is one at least");
        let count = last.to + last.to_size[0] * last.to_size[1];
        let buffer = |label, size, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | Usage::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let far = buffer("how far it is", u64::from(count) * 4, Usage::STORAGE);
        let look = buffer("look", size_of::<Look>() as u64, Usage::UNIFORM);
        let steps = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("levels"),
            size: levels.len() as u64 * STEP,
            usage: Usage::UNIFORM,
            mapped_at_creation: true,
        });
        if let Ok(mut to) = steps.slice(..).get_mapped_range_mut() {
            to.copy_from_slice(cast_slice(&levels));
        }
        steps.unmap();
        let one = wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: &steps,
            offset: 0,
            size: wgpu::BufferSize::new(STEP),
        });
        Far {
            made_from: group(
                device,
                "how far it is",
                &self.making,
                &[
                    (0, look.as_entire_binding()),
                    (1, one),
                    (2, far.as_entire_binding()),
                ],
            ),
            picture: group(
                device,
                "distance",
                &self.pictures,
                &[(0, wgpu::BindingResource::TextureView(distance))],
            ),
            buffer: far,
            look,
            levels,
            size,
        }
    }

    /// Whether to look for what is hidden, as far as the last pictures tell. `pieces` are triangles that were left
    /// out of large models.
    pub(super) fn pays(&mut self, pieces: u64) -> bool {
        if self.rests > 0 {
            self.rests -= 1;
            return false;
        }
        if self.knows && self.left_out + pieces < PAYS {
            (self.rests, self.knows) = (RESTS, false);
            return false;
        }
        true
    }

    /// Starts anew.
    pub(super) fn begin(&mut self) {
        self.collect();
        self.all.clear();
        self.drawn.clear();
        (self.deep, self.deep_lists) = (0, 0);
        self.asked = None;
    }

    /// Has the card decide which of these to draw. Those of the pass for depth come before the others.
    pub(super) fn gate(&mut self, batches: &mut [ModelBatch], all: &[Drawn], deep: bool) {
        for batch in batches {
            if batch.is_listed() {
                continue;
            }
            let list = self.drawn.len() as u32;
            // Those that were wrongly left out of the pass for depth are kept behind it.
            let first = (self.all.len() + self.deep) as u32;
            batch.gate = Some(Gate { list, first });
            for (place, at) in batch.instances.clone().zip(batch.each()) {
                let drawn = &all[at as usize];
                self.all.push(Thing {
                    center: drawn.center,
                    list,
                    half: drawn.half,
                    first,
                    place,
                    seen: 0,
                    pad: [0; 2],
                });
            }
            let (first, count) = batch.range(all);
            self.drawn.push([count, 0, first, 0, 0]);
        }
        if deep {
            self.deep = self.all.len();
            self.deep_lists = self.drawn.len();
            // The same again for what was wrongly left out.
            self.drawn.extend_from_within(..);
        }
    }

    /// Everything is known. `matrix` is the one of this picture, `away` gives how far away a place is, and `places`
    /// has the copies of all batches.
    pub(super) fn prepare(
        &mut self,
        ctx: &GpuContext,
        far: &Far,
        (matrix, away): ([f32; 16], [f32; 4]),
        places: Option<&wgpu::Buffer>,
    ) {
        let mut look = Look {
            matrix,
            size: [far.size.0 as f32, far.size.1 as f32],
            levels: far.levels.len() as f32,
            pad: 0.0,
            starts: [0.0; 16],
            away,
        };
        for (to, level) in look.starts.iter_mut().zip(&far.levels) {
            *to = (level.to - HEAD) as f32;
        }
        ctx.queue.write_buffer(&far.look, 0, bytes_of(&look));
        let Some(places) = places.filter(|_| !self.all.is_empty()) else {
            (self.left_out, self.knows) = (0, true);
            return;
        };
        let end = self.drawn.len() * LIST;
        // The last list is only there for the number of triangles.
        self.drawn.push([0; LIST]);
        self.things.write(ctx, &self.all);
        self.lists.write(ctx, &self.drawn);
        self.counts.write(
            ctx,
            &[
                self.deep as u32,
                self.all.len() as u32,
                self.deep_lists as u32,
                end as u32,
            ],
        );
        let size = (self.all.len() + self.deep) as u64 * size_of::<Placement>() as u64;
        if self.shown.as_ref().is_none_or(|shown| shown.size() < size) {
            self.shown = Some(ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("copies that are seen"),
                size: size.next_power_of_two().max(4096),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::VERTEX,
                mapped_at_creation: false,
            }));
        }
        let shown = self.shown.as_ref().expect("it was made if there was none");
        let of = |stream: &Stream| {
            stream
                .buffer
                .clone()
                .expect("there is something to ask for")
        };
        let (counts, things, lists) = (of(&self.counts), of(&self.things), of(&self.lists));
        self.asked = Some(group(
            &ctx.device,
            "what is hidden",
            &self.asking,
            &[
                (3, far.buffer.as_entire_binding()),
                (4, counts.as_entire_binding()),
                (5, things.as_entire_binding()),
                (6, lists.as_entire_binding()),
                (7, places.as_entire_binding()),
                (8, shown.as_entire_binding()),
            ],
        ));
    }

    pub(super) fn need(&mut self, device: &wgpu::Device) {
        if self.pipelines.is_some() {
            return;
        }
        let module = super::pipelines::trusted(
            device,
            wgpu::ShaderModuleDescriptor {
                label: Some("hidden"),
                source: wgpu::ShaderSource::Wgsl(source(Sampling::One, "hidden").into()),
            },
        );
        let pipeline = |entry, groups: &[&wgpu::BindGroupLayout]| {
            let groups: Vec<_> = groups.iter().map(|group| Some(*group)).collect();
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(entry),
                bind_group_layouts: &groups,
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
        self.pipelines = Some(Pipelines {
            head: pipeline("cs_head", &[&self.making]),
            first: pipeline("cs_first", &[&self.making, &self.pictures]),
            next: pipeline("cs_next", &[&self.making]),
            before: pipeline("cs_before", &[&self.asking]),
            after: pipeline("cs_after", &[&self.asking]),
        });
    }

    fn pass<'a>(encoder: &'a mut wgpu::CommandEncoder, stamps: Stamps) -> wgpu::ComputePass<'a> {
        encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("what is hidden"),
            timestamp_writes: stamps.compute(Part::Hidden),
        })
    }

    /// Finds what the last picture does not hide, for the pass for depth.
    pub(super) fn before(&self, encoder: &mut wgpu::CommandEncoder, stamps: Stamps) {
        if let (Some(pipelines), Some(asked)) = (&self.pipelines, &self.asked) {
            let mut pass = Self::pass(encoder, stamps);
            pass.set_bind_group(0, asked, &[]);
            pass.set_pipeline(&pipelines.before);
            pass.dispatch_workgroups((self.deep as u32).div_ceil(64), 1, 1);
        }
    }

    /// Measures how far things are in the picture as it is now.
    pub(super) fn measure(&self, encoder: &mut wgpu::CommandEncoder, far: &Far, stamps: Stamps) {
        let Some(pipelines) = &self.pipelines else {
            return;
        };
        let mut pass = Self::pass(encoder, stamps);
        pass.set_bind_group(1, &far.picture, &[]);
        for (i, level) in (0..).zip(&far.levels) {
            let step = i * STEP as u32;
            pass.set_bind_group(0, &far.made_from, &[step]);
            if i == 0 {
                pass.set_pipeline(&pipelines.first);
            } else {
                pass.set_pipeline(&pipelines.next);
            }
            let [x, y] = level.to_size.map(|side| side.div_ceil(8));
            pass.dispatch_workgroups(x, y, 1);
        }
        pass.set_pipeline(&pipelines.head);
        pass.dispatch_workgroups(1, 1, 1);
    }

    /// Finds what this picture does not hide, for the lit pass, and what is missing in its depth.
    pub(super) fn after(&self, encoder: &mut wgpu::CommandEncoder, stamps: Stamps) {
        let (Some(pipelines), Some(asked), Some(lists)) =
            (&self.pipelines, &self.asked, &self.lists.buffer)
        else {
            return;
        };
        let mut pass = Self::pass(encoder, stamps);
        pass.set_bind_group(0, asked, &[]);
        pass.set_pipeline(&pipelines.after);
        pass.dispatch_workgroups((self.all.len() as u32).div_ceil(64), 1, 1);
        drop(pass);
        if self.state.load(Ordering::Acquire) == FREE {
            let at = (self.drawn.len() as u64 - 1) * LIST_BYTES;
            encoder.copy_buffer_to_buffer(lists, at, &self.told, 0, 4);
        }
    }

    /// The commands of [`Self::after`] are on their way.
    pub(super) fn submitted(&self) {
        if self.asked.is_none() || self.state.load(Ordering::Acquire) != FREE {
            return;
        }
        self.state.store(PENDING, Ordering::Release);
        let state = self.state.clone();
        let slice = self.told.slice(..);
        slice.map_async(wgpu::MapMode::Read, move |result| {
            // A failed map means the device is gone.
            if result.is_ok() {
                state.store(READY, Ordering::Release);
            }
        });
    }

    fn collect(&mut self) {
        if self.state.load(Ordering::Acquire) != READY {
            return;
        }
        if let Ok(bytes) = self.told.slice(..).get_mapped_range() {
            self.left_out = u64::from(cast_slice::<u8, u32>(&bytes)[0]);
            self.knows = true;
        }
        self.told.unmap();
        self.state.store(FREE, Ordering::Release);
    }

    pub(super) fn lists(&self) -> Option<Lists<'_>> {
        self.asked.as_ref()?;
        Some(Lists {
            lists: self.lists.buffer.as_ref()?,
            shown: self.shown.as_ref()?,
            revealed: Gate {
                list: self.deep_lists as u32,
                first: self.deep as u32,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squares_cover_every_pixel() {
        for size in [(1920, 1080), (1, 1), (5, 3), (4099, 17), (640, 360)] {
            let all = levels(size);
            let mut end = HEAD;
            for (i, level) in all.iter().enumerate() {
                assert_eq!(level.to, end);
                end += level.to_size[0] * level.to_size[1];
                // The square with the last pixel is the last one.
                let shift = 1 + i;
                let last = [size.0, size.1].map(|side| (side - 1) >> shift);
                assert_eq!(level.to_size, last.map(|at| at + 1));
            }
            assert_eq!(all.last().unwrap().to_size, [1, 1]);
        }
    }
}

//! GPU time per part of the frame, read back without stalling the frame that measured it.
use crate::GpuContext;
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use profiler::{Gpu, GpuPass};

/// Two for each pass. Passes beyond that many go without, which only many outlines can cause.
const MARKS: u32 = 128;
const BYTES: u64 = MARKS as u64 * 8;

/// What a pass of the frame is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    /// Rays that look for bounced light, which take as long for a picture of any size.
    Bounce,
    /// The light of that on what the picture shows.
    Bounced,
    /// What smooth surfaces mirror.
    Mirrors,
    Mist,
    Clouds,
    Pieces,
    LampShadows,
    /// The far shadows of the sun, the middle ones and the near ones.
    FarShadow,
    MiddleShadow,
    NearShadow,
    Depth,
    /// Finding what stands behind other things.
    Hidden,
    Occlusion,
    Grass,
    Solid,
    /// With the copy of the scene that shows through it.
    Water,
    /// Glass, particles and all else that is drawn over the solid scene.
    Clear,
    /// Where everything was in the last picture.
    Past,
    Resolve,
    /// What a lens blurs.
    Focus,
    /// What moves while the shutter is open.
    Shutter,
    Bloom,
    Present,
    Marks,
}

/// Milliseconds the GPU spent on one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuTimes {
    pub shadow_ms: f64,
    /// Depth pass and ambient occlusion.
    pub depth_ms: f64,
    pub scene_ms: f64,
    /// Resolve, bloom, tone mapping and overlay.
    pub post_ms: f64,
    /// From the start of the first pass to the end of the last.
    pub total_ms: f64,
    /// What each of [`Self::PARTS`] adds to that. Passes overlap, so this is the time from the end
    /// of the pass before to its own.
    pub part_ms: [f64; Self::PARTS.len()],
}

impl GpuTimes {
    /// In the order they are drawn.
    pub const PARTS: [&str; 24] = [
        "bounced light",
        "bounced light on what is seen",
        "what smooth surfaces mirror",
        "light in the air",
        "clouds",
        "pieces of large models",
        "shadows of lamps",
        "shadows of the sun, far",
        "shadows of the sun, middle",
        "shadows of the sun, near",
        "depth",
        "what is hidden",
        "ambient occlusion",
        "blades of grass",
        "solid surfaces",
        "water",
        "particles and glass",
        "ways since the last picture",
        "samples to pixels",
        "out of focus",
        "blur of what moves",
        "bloom",
        "tone and overlay",
        "marks",
    ];

    /// From the start and end of each pass in milliseconds, in the order they were recorded.
    fn new(passes: &[(Part, [f64; 2])]) -> Self {
        let mut part_ms = [0.0; Self::PARTS.len()];
        let start = passes.first().map_or(0.0, |(_, [start, _])| *start);
        let mut done = start;
        for (part, [_, end]) in passes {
            part_ms[*part as usize] += (end - done).max(0.0);
            done = done.max(*end);
        }
        let sum = |from: Part, to: Part| part_ms[from as usize..=to as usize].iter().sum();
        Self {
            shadow_ms: sum(Part::LampShadows, Part::NearShadow),
            depth_ms: sum(Part::Depth, Part::Occlusion),
            scene_ms: sum(Part::Grass, Part::Clear),
            post_ms: sum(Part::Past, Part::Marks),
            total_ms: done - start,
            part_ms,
        }
    }
}

const FREE: u8 = 0;
const PENDING: u8 = 1;
const READY: u8 = 2;

pub(super) struct Slot {
    queries: wgpu::QuerySet,
    resolved: wgpu::Buffer,
    readback: wgpu::Buffer,
    state: Arc<AtomicU8>,
    /// The passes that wrote its queries.
    passes: RefCell<Vec<Part>>,
    /// How many groups of rays looked for bounced light.
    groups: u32,
}

pub(super) struct Timer {
    slots: Vec<Slot>,
    active: Option<usize>,
    period_ns: f64,
    latest: Option<GpuTimes>,
    fresh: Option<(GpuTimes, u32)>,
    live: Gpu,
}

/// The queries of the frame being recorded.
#[derive(Clone, Copy)]
pub(super) struct Stamps<'a>(Option<&'a Slot>);

impl<'a> Stamps<'a> {
    /// The same for a pass that computes.
    pub(super) fn compute(self, part: Part) -> Option<wgpu::ComputePassTimestampWrites<'a>> {
        self.pass(part).map(|of| wgpu::ComputePassTimestampWrites {
            query_set: of.query_set,
            beginning_of_pass_write_index: of.beginning_of_pass_write_index,
            end_of_pass_write_index: of.end_of_pass_write_index,
        })
    }

    /// Timestamps for the next pass.
    pub(super) fn pass(self, part: Part) -> Option<wgpu::RenderPassTimestampWrites<'a>> {
        let slot = self.0?;
        let mut passes = slot.passes.borrow_mut();
        let first = passes.len() as u32 * 2;
        if first >= MARKS {
            return None;
        }
        passes.push(part);
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &slot.queries,
            beginning_of_pass_write_index: Some(first),
            end_of_pass_write_index: Some(first + 1),
        })
    }
}

/// Asks the GPU what time it is, in ticks, and waits for it to answer. The adapter has timestamps.
fn clock(ctx: &GpuContext) -> impl FnMut() -> Option<u64> {
    use wgpu::BufferUsages as Usage;
    let label = Some("clock");
    let buffer = |usage| {
        ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label,
            size: 16,
            usage,
            mapped_at_creation: false,
        })
    };
    let queries = ctx.device.create_query_set(&wgpu::QuerySetDescriptor {
        label,
        ty: wgpu::QueryType::Timestamp,
        count: 2,
    });
    let resolved = buffer(Usage::QUERY_RESOLVE | Usage::COPY_SRC);
    let readback = buffer(Usage::MAP_READ | Usage::COPY_DST);
    let (device, queue) = (ctx.device.clone(), ctx.queue.clone());
    move || {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label });
        // A pass with nothing in it, as those are what every adapter with timestamps can time.
        drop(encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label,
            timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
                query_set: &queries,
                beginning_of_pass_write_index: Some(0),
                end_of_pass_write_index: Some(1),
            }),
        }));
        encoder.resolve_query_set(&queries, 0..2, &resolved, 0);
        encoder.copy_buffer_to_buffer(&resolved, 0, &readback, 0, 16);
        crate::submit(&queue, Some(encoder.finish()));
        readback.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        crate::wait_idle(&device);
        let ticks = {
            let bytes = readback.slice(..).get_mapped_range().ok()?;
            u64::from_le_bytes(*bytes.first_chunk()?)
        };
        readback.unmap();
        Some(ticks)
    }
}

impl Timer {
    /// `None` when the adapter has no timestamp queries.
    pub(super) fn new(ctx: &GpuContext) -> Option<Self> {
        if !ctx.features.contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let buffer = |usage| {
            ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("frame times"),
                size: BYTES,
                usage,
                mapped_at_creation: false,
            })
        };
        use wgpu::BufferUsages as Usage;
        let slots = (0..4)
            .map(|_| Slot {
                queries: ctx.device.create_query_set(&wgpu::QuerySetDescriptor {
                    label: Some("frame times"),
                    ty: wgpu::QueryType::Timestamp,
                    count: MARKS,
                }),
                resolved: buffer(Usage::QUERY_RESOLVE | Usage::COPY_SRC),
                readback: buffer(Usage::MAP_READ | Usage::COPY_DST),
                state: Arc::new(AtomicU8::new(FREE)),
                passes: RefCell::default(),
                groups: 0,
            })
            .collect();
        Some(Self {
            slots,
            active: None,
            period_ns: f64::from(ctx.queue.get_timestamp_period()),
            latest: None,
            fresh: None,
            live: Gpu::default(),
        })
    }

    /// Collects finished measurements and claims a free slot. With every slot still in flight the
    /// frame simply goes unmeasured. `groups` is how many groups of rays look for bounced light in it.
    pub(super) fn begin(&mut self, ctx: &GpuContext, groups: u32) {
        self.collect();
        let period = self.period_ns as f32;
        self.live.follow("scene", period, || clock(ctx));
        let free = |slot: &Slot| slot.state.load(Ordering::Acquire) == FREE;
        self.active = self.slots.iter().position(free);
        if let Some(slot) = self.active {
            self.slots[slot].passes.get_mut().clear();
            self.slots[slot].groups = groups;
        }
    }

    pub(super) fn stamps(timer: Option<&Self>) -> Stamps<'_> {
        Stamps(timer.and_then(|t| t.active.map(|i| &t.slots[i])))
    }

    pub(super) fn resolve(&self, encoder: &mut wgpu::CommandEncoder) {
        if let Some(slot) = self.active.map(|i| &self.slots[i]) {
            let written = slot.passes.borrow().len() as u32 * 2;
            encoder.resolve_query_set(&slot.queries, 0..written, &slot.resolved, 0);
            encoder.copy_buffer_to_buffer(&slot.resolved, 0, &slot.readback, 0, BYTES);
        }
    }

    pub(super) fn submitted(&mut self) {
        if let Some(slot) = self.active.take().map(|i| &self.slots[i]) {
            slot.state.store(PENDING, Ordering::Release);
            let state = slot.state.clone();
            slot.readback
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    // A failed map means the device is gone, and the slot stays out of use.
                    if result.is_ok() {
                        state.store(READY, Ordering::Release);
                    }
                });
        }
    }

    fn collect(&mut self) {
        for slot in &self.slots {
            if slot.state.load(Ordering::Acquire) != READY {
                continue;
            }
            let ticks: Vec<u64> = {
                let bytes = slot
                    .readback
                    .slice(..)
                    .get_mapped_range()
                    .expect("the buffer is mapped");
                bytes
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|b| u64::from_le_bytes(*b))
                    .collect()
            };
            slot.readback.unmap();
            slot.state.store(FREE, Ordering::Release);
            let at =
                |i: usize| ticks[i].wrapping_sub(ticks[0]) as i64 as f64 * self.period_ns * 1e-6;
            let passes = slot.passes.borrow();
            self.live.show(|| {
                let pass = |(i, part): (usize, &Part)| GpuPass {
                    name: GpuTimes::PARTS[*part as usize],
                    begin: ticks[2 * i],
                    end: ticks[2 * i + 1],
                };
                passes.iter().enumerate().map(pass).collect()
            });
            let passes = passes.iter().enumerate();
            let passes: Vec<_> = passes
                .map(|(i, part)| (*part, [at(2 * i), at(2 * i + 1)]))
                .collect();
            let times = GpuTimes::new(&passes);
            self.latest = Some(times);
            self.fresh = Some((times, slot.groups));
        }
    }

    /// As [`Self::take`], for the renderer's own use, with how many groups of rays looked for bounced light.
    pub(super) fn fresh(&mut self) -> Option<(GpuTimes, u32)> {
        self.collect();
        self.fresh.take()
    }

    /// The most recent finished measurement, handed out once.
    pub(super) fn take(&mut self) -> Option<GpuTimes> {
        self.collect();
        self.latest.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_passes_add_up_to_the_whole() {
        let times = GpuTimes::new(&[
            (Part::NearShadow, [0.0, 2.0]),
            // Begins before the shadows are done.
            (Part::Depth, [1.0, 3.0]),
            // Ends before the depth does.
            (Part::Solid, [2.0, 2.5]),
            (Part::Bloom, [3.0, 4.0]),
            (Part::Bloom, [4.5, 5.0]),
        ]);
        assert_eq!(times.shadow_ms, 2.0);
        assert_eq!(
            (times.depth_ms, times.scene_ms, times.post_ms),
            (1.0, 0.0, 2.0)
        );
        assert_eq!(times.total_ms, 5.0);
        assert_eq!(times.part_ms.iter().sum::<f64>(), times.total_ms);
        assert_eq!(times.part_ms[Part::Bloom as usize], 2.0);
        assert_eq!(GpuTimes::PARTS[Part::Marks as usize], "marks");
        assert_eq!(GpuTimes::new(&[]), GpuTimes::default());
    }
}

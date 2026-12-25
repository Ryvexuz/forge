//! GPU time per part of the frame, read back without stalling the frame that measured it.
use crate::GpuContext;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

const MARKS: u32 = 8;
const BYTES: u64 = MARKS as u64 * 8;

/// A stretch of the frame between two timestamps.
#[derive(Clone, Copy)]
pub(super) enum Part {
    Shadow,
    Depth,
    Scene,
    Post,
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
}

const FREE: u8 = 0;
const PENDING: u8 = 1;
const READY: u8 = 2;

struct Slot {
    queries: wgpu::QuerySet,
    resolved: wgpu::Buffer,
    readback: wgpu::Buffer,
    state: Arc<AtomicU8>,
}

pub(super) struct Timer {
    slots: Vec<Slot>,
    active: Option<usize>,
    period_ns: f64,
    latest: Option<GpuTimes>,
    fresh: Option<GpuTimes>,
}

/// The queries of the frame being recorded.
#[derive(Clone, Copy)]
pub(super) struct Stamps<'a>(Option<&'a wgpu::QuerySet>);

impl<'a> Stamps<'a> {
    /// Timestamps for a pass that opens a part, closes it, or both.
    pub(super) fn pass(
        self,
        part: Part,
        opens: bool,
        closes: bool,
    ) -> Option<wgpu::RenderPassTimestampWrites<'a>> {
        let first = part as u32 * 2;
        self.0
            .filter(|_| opens || closes)
            .map(|query_set| wgpu::RenderPassTimestampWrites {
                query_set,
                beginning_of_pass_write_index: opens.then_some(first),
                end_of_pass_write_index: closes.then_some(first + 1),
            })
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
            })
            .collect();
        Some(Self {
            slots,
            active: None,
            period_ns: f64::from(ctx.queue.get_timestamp_period()),
            latest: None,
            fresh: None,
        })
    }

    /// Collects finished measurements and claims a free slot. With every slot still in flight the
    /// frame simply goes unmeasured.
    pub(super) fn begin(&mut self) {
        self.collect();
        let free = |slot: &Slot| slot.state.load(Ordering::Acquire) == FREE;
        self.active = self.slots.iter().position(free);
    }

    pub(super) fn stamps(timer: Option<&Self>) -> Stamps<'_> {
        Stamps(timer.and_then(|t| t.active.map(|i| &t.slots[i].queries)))
    }

    pub(super) fn resolve(&self, encoder: &mut wgpu::CommandEncoder) {
        if let Some(slot) = self.active.map(|i| &self.slots[i]) {
            encoder.resolve_query_set(&slot.queries, 0..MARKS, &slot.resolved, 0);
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
            let span = |a: usize, b: usize| {
                ticks[b].saturating_sub(ticks[a]) as f64 * self.period_ns * 1e-6
            };
            self.latest = Some(GpuTimes {
                shadow_ms: span(0, 1),
                depth_ms: span(2, 3),
                scene_ms: span(4, 5),
                post_ms: span(6, 7),
                total_ms: span(0, 7),
            });
            self.fresh = self.latest;
        }
    }

    /// As [`Self::take`], for the renderer's own use.
    pub(super) fn fresh(&mut self) -> Option<GpuTimes> {
        self.collect();
        self.fresh.take()
    }

    /// The most recent finished measurement, handed out once.
    pub(super) fn take(&mut self) -> Option<GpuTimes> {
        self.collect();
        self.latest.take()
    }
}

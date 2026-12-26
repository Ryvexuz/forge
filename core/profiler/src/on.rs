use std::time::Instant;

use tracy_client::{Client, GpuContext, GpuContextType};

use crate::GpuPass;

#[doc(hidden)]
pub use tracy_client as client;

/// Measures until the end of the block.
#[macro_export]
macro_rules! zone {
    ($name:literal) => {
        let _zone = $crate::open!($name);
    };
}

/// Begins to measure something that ends with [`Zone::end`].
#[macro_export]
macro_rules! open {
    ($name:literal) => {
        $crate::Zone::new($crate::client::span_location!($name))
    };
}

/// Draws a number over time.
#[macro_export]
macro_rules! plot {
    ($name:literal, $value:expr) => {
        $crate::client::Client::start().plot($crate::client::plot_name!($name), $value as f64)
    };
}

/// In a program, outside of all functions: follows what memory it takes.
#[macro_export]
macro_rules! follow_memory {
    () => {
        #[global_allocator]
        static MEMORY: $crate::client::ProfiledAllocator<::std::alloc::System> =
            $crate::client::ProfiledAllocator::new(::std::alloc::System, 0);
    };
}

/// Those that are open on one thread end in the opposite order.
pub struct Zone(#[expect(dead_code, reason = "ends it when it is dropped")] tracy_client::Span);

impl Zone {
    #[doc(hidden)]
    #[inline]
    pub fn new(place: &'static tracy_client::SpanLocation) -> Self {
        Self(Client::start().span(place, 0))
    }

    pub fn end(self) {}
}

/// A picture is done.
pub fn frame() {
    Client::start().frame_mark();
}

/// A step of the game is done.
pub fn step() {
    Client::start().secondary_frame_mark(tracy_client::frame_name!("step"));
}

/// When something was. Nobody looks at the clock without the feature.
#[derive(Clone, Copy, Debug)]
pub struct Moment(Instant);

impl Moment {
    pub fn now() -> Self {
        Self(Instant::now())
    }
}

/// Shows what a GPU does.
#[derive(Default)]
pub struct Gpu {
    row: Option<GpuContext>,
    /// The first moment, and how many frames came since.
    begun: Option<(Moment, u32)>,
    /// How far the clock of the GPU is ahead of the time since then, in nanoseconds.
    ahead: f64,
}

/// Frames that are only looked at to lay the clock of the GPU over the one of the processor. A GPU
/// begins with a frame when it has it or later, so the one it began with soonest tells it best.
const SETTLE: u32 = 10;

impl Gpu {
    /// Shows the passes of one frame in the row `name`, in the order they were recorded. `period` is
    /// how many nanoseconds a tick of the GPU has, and `sent` is the moment before the frame was
    /// handed to it. They are only asked for while the profiler is connected.
    pub fn show(
        &mut self,
        name: &'static str,
        period: f32,
        sent: Option<Moment>,
        passes: impl FnOnce() -> Vec<GpuPass>,
    ) {
        if !Client::is_connected() {
            // The clocks drift apart, so the next connection lays them over each other again.
            *self = Self::default();
            return;
        }
        let passes = passes();
        let (Some(first), Some(sent)) = (passes.first(), sent) else {
            return;
        };
        let period = f64::from(period);
        if self.row.is_none() {
            let (begun, frames) = self.begun.get_or_insert((sent, 0));
            let since = |moment: Instant| (moment - begun.0).as_nanos() as f64;
            let ahead = first.begin as f64 * period - since(sent.0);
            self.ahead = if *frames == 0 {
                ahead
            } else {
                self.ahead.min(ahead)
            };
            let now = (since(Instant::now()) + self.ahead) / period;
            *frames += 1;
            if *frames < SETTLE {
                return;
            }
            let kind = GpuContextType::Vulkan;
            let row = Client::start().new_gpu_context(Some(name), kind, now as i64, period as f32);
            self.row = row.ok();
        }
        let Some(row) = &self.row else {
            return;
        };
        // A pass can begin before the one before it is over. Only what it adds is its own, as in the
        // times that the renderer gives.
        let mut done = first.begin;
        for pass in &passes {
            let begin = pass.begin.max(done);
            if pass.end <= begin {
                continue;
            }
            done = pass.end;
            let Ok(mut zone) = row.span_alloc(pass.name, "", file!(), line!()) else {
                return;
            };
            zone.end_zone();
            zone.upload_timestamp_start(begin as i64);
            zone.upload_timestamp_end(pass.end as i64);
        }
    }
}

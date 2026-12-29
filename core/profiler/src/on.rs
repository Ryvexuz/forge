use std::time::{Duration, Instant};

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

/// Begins to add up from nothing.
#[inline(always)]
pub fn begin() {}

/// What each zone took since [`begin`], divided by `parts`. Only with the feature `sums`.
#[inline(always)]
pub fn summed(_: usize) -> Option<String> {
    None
}

/// Shows what a GPU does.
#[derive(Default)]
pub struct Gpu(Option<GpuContext>);

/// How often a GPU is asked for its time at most. The answer that came soonest counts.
const MOST_ASKED: usize = 60;
/// An answer within this time is good enough.
const SOON: Duration = Duration::from_micros(400);
/// After this the best answer so far has to do.
const PATIENCE: Duration = Duration::from_millis(300);

impl Gpu {
    /// Comes before a frame. When the profiler has connected since the last one, this lays the clock
    /// of the GPU over the one of the processor, for the row `name`. `period` is how many nanoseconds
    /// a tick of the GPU has. `clock` prepares to ask it for its time and gives what does so: that
    /// waits for the answer, which was true at some moment in between.
    pub fn follow<Ask: FnMut() -> Option<u64>>(
        &mut self,
        name: &'static str,
        period: f32,
        clock: impl FnOnce() -> Ask,
    ) {
        if !Client::is_connected() {
            // The clocks drift apart, so the next connection does it again.
            self.0 = None;
            return;
        }
        if self.0.is_some() {
            return;
        }
        let mut ask = clock();
        let begun = Instant::now();
        let mut best: Option<(Duration, Instant, u64)> = None;
        for _ in 0..MOST_ASKED {
            let asked = Instant::now();
            let Some(ticks) = ask() else {
                return;
            };
            // When the GPU is busy, waiting for its turn takes the time and not the way back.
            let answered = Instant::now();
            let took = answered - asked;
            if best.is_none_or(|(least, ..)| took < least) {
                best = Some((took, answered, ticks));
            }
            if took < SOON || begun.elapsed() > PATIENCE {
                break;
            }
        }
        let Some((took, answered, ticks)) = best else {
            return;
        };
        let now = ticks as f64 + answered.elapsed().as_nanos() as f64 / f64::from(period);
        let client = Client::start();
        let took = took.as_secs_f64() * 1e3;
        client.message(
            &format!("{name}: the GPU is shown at most {took:.2} ms too late"),
            0,
        );
        let kind = GpuContextType::Vulkan;
        self.0 = (client.new_gpu_context(Some(name), kind, now as i64, period)).ok();
    }

    /// Shows the passes of one frame, in the order they were recorded. They are only asked for while
    /// the profiler is connected.
    pub fn show(&mut self, passes: impl FnOnce() -> Vec<GpuPass>) {
        let Some(row) = self.0.as_ref().filter(|_| Client::is_connected()) else {
            return;
        };
        // A pass can begin before the one before it is over. Only what it adds is its own, as in the
        // times that the renderer gives.
        let mut done = 0;
        for pass in passes() {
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

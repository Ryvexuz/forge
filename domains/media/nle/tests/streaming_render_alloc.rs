//! A streaming render without gap frames allocates no black picture.
//! Its own test binary because it installs a counting global allocator.

use nle::{FrameAudioSink, FrameSource, NleTimeline, RenderedFrame, ResolutionTier};
use nle::{StreamingPreview, StreamingRenderPipeline};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counting;

thread_local! {
    static BYTES: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: forwards to `System` unchanged and only adds a thread-local tally.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = BYTES.try_with(|b| b.set(b.get() + layout.size()));
        // SAFETY: same layout contract as the caller's.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System.alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn allocated() -> usize {
    BYTES.with(Cell::get)
}

struct Grey;

impl FrameSource for Grey {
    fn frame_count(&self, _: u32) -> Option<u64> {
        Some(3)
    }
    fn decode(&mut self, _: u32, _: u64, w: u32, h: u32) -> Result<Vec<u8>, String> {
        Ok([128, 128, 128, 255].repeat(w as usize * h as usize))
    }
}

struct Discard;

impl FrameAudioSink for Discard {
    fn write_frame(&mut self, _: &RenderedFrame<'_>) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn gapless_cached_render_allocates_less_than_one_frame() {
    const TPS: u64 = 705_600;
    const STEP: u64 = TPS / 24;
    const FULL: (u32, u32) = (640, 360);
    let frame_bytes = 640 * 360 * 4;
    let mut tl = NleTimeline::new(TPS, 24, 2, 4);
    let v = tl.add_track("V1").unwrap();
    tl.add_clip(v, 1, 0, 3 * STEP, 0, 3 * STEP).unwrap();
    let mut preview = StreamingPreview::new(Grey, 24, FULL, (320, 180), 8 * frame_bytes).unwrap();
    let render = StreamingRenderPipeline::new(ResolutionTier::Full4K);
    render
        .render(&tl, &mut preview, None, &mut Discard)
        .unwrap();

    let before = allocated();
    let report = render
        .render(&tl, &mut preview, None, &mut Discard)
        .unwrap();
    let used = allocated() - before;
    assert_eq!((report.cache_hits, report.gap_frames), (3, 0));
    assert!(used < frame_bytes, "{used} bytes allocated");
}

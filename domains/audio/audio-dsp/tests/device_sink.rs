//! Live `DeviceSink` on SDL3's headless drivers. Each case runs in a child
//! process so the SDL driver choice and the allocation counter stay isolated,
//! and so no case ever plays through the runner's real speakers.
#![cfg(target_os = "linux")]

use audio_dsp::block::Block;
use audio_dsp::sink::{DeviceSink, Sink};
use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[global_allocator]
static ALLOCATOR: Counting = Counting;
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
struct Counting;

// SAFETY: Forwards every call unchanged to System and only counts requests.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: Caller upholds the layout contract.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: Caller upholds the layout contract.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: ptr came from System with this layout.
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: ptr came from System with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

const RATE: u32 = 48_000;
const BLOCK: usize = 512;

fn child(case: &str, driver: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", case, "--nocapture", "--test-threads", "1"])
        .env("FORGE_DSP_SINK_CASE", case)
        .env_remove("SDL_DYNAMIC_API")
        .env_remove("SDL3_DYNAMIC_API")
        .env("SDL_AUDIO_DRIVER", driver);
    cmd
}

fn in_child(case: &str) -> bool {
    std::env::var("FORGE_DSP_SINK_CASE").as_deref() == Ok(case)
}

fn tone(block: &mut Block, index: usize) {
    for (i, frame) in block
        .samples_mut()
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .enumerate()
    {
        let t = (index * BLOCK + i) as f32 / RATE as f32;
        let v = 0.1 * (std::f32::consts::TAU * 220.0 * t).sin();
        frame.fill(v);
    }
}

#[test]
fn streams_without_allocating_or_underflowing() {
    let case = "streams_without_allocating_or_underflowing";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    let mut sink = DeviceSink::open_default(RATE, 2, BLOCK).unwrap();
    let mut block = Block::new(BLOCK, 2, RATE).unwrap();
    assert!(
        sink.write_block(&Block::new(BLOCK, 1, RATE).unwrap())
            .is_err(),
        "format mismatch accepted"
    );
    let blocks = 2 * RATE as usize / BLOCK;
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for i in 0..blocks {
        tone(&mut block, i);
        sink.write_block(&block).unwrap();
    }
    let allocations = ALLOCATIONS.load(Ordering::Relaxed) - before;
    assert!(sink.is_running());
    assert_eq!(sink.xruns(), 0);
    assert_eq!(sink.frames_written(), (blocks * BLOCK) as u64);
    let ev = sink.finish().unwrap();
    println!("allocations={allocations} {ev:?}");
    assert_eq!(
        allocations, 0,
        "steady-state write_block or callback allocated"
    );
    assert_eq!(ev.driver, "dummy");
    assert_eq!(ev.frames_written, (blocks * BLOCK) as u64);
    assert!(ev.transport_continuity().is_clean(), "{ev:?}");
}

#[test]
fn a_stalled_renderer_is_counted_as_an_xrun() {
    let case = "a_stalled_renderer_is_counted_as_an_xrun";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    let mut sink = DeviceSink::open_default(RATE, 2, BLOCK).unwrap();
    let mut block = Block::new(BLOCK, 2, RATE).unwrap();
    for i in 0..16 {
        tone(&mut block, i);
        sink.write_block(&block).unwrap();
    }
    assert_eq!(sink.xruns(), 0);
    // Fault injection: the renderer misses far more than the queued audio.
    std::thread::sleep(Duration::from_millis(400));
    assert!(sink.xruns() > 0, "starved device not reported");
    for i in 16..24 {
        tone(&mut block, i);
        sink.write_block(&block).unwrap();
    }
    let ev = sink.finish().unwrap();
    assert!(ev.ring_underflows > 0);
    assert!(!ev.transport_continuity().is_clean());
    assert_eq!(ev.frames_written, 24 * BLOCK as u64);
}

#[test]
fn a_finite_segment_keeps_real_starvation_evidence_when_streaming_resumes() {
    let case = "a_finite_segment_keeps_real_starvation_evidence_when_streaming_resumes";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    let block = Block::new(BLOCK, 2, RATE).unwrap();
    let mut sink = DeviceSink::open_default(RATE, 2, BLOCK).unwrap();
    assert!(!sink.is_running());
    sink.write_final_block(&block).unwrap();
    assert!(sink.is_running());
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(sink.xruns(), 0);
    sink.write_block(&block).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let misses = sink.xruns();
    assert!(misses > 0, "continuous playback was starved");
    sink.write_final_block(&block).unwrap();
    let ev = sink.finish().unwrap();
    assert!(ev.ring_underflows >= misses, "{ev:?}");
    assert!(!ev.transport_continuity().is_clean());
    assert_eq!(ev.frames_written, 3 * BLOCK as u64);
}

#[test]
fn explicit_resume_below_prefill_is_visible_and_ring_sizes_cannot_wrap() {
    let case = "explicit_resume_below_prefill_is_visible_and_ring_sizes_cannot_wrap";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    assert!(DeviceSink::open_default(RATE, 2, usize::MAX).is_err());
    let mut sink = DeviceSink::open_default(RATE, 2, BLOCK).unwrap();
    assert!(sink.start().is_err());
    assert!(!sink.is_running());
    sink.write_block(&Block::new(BLOCK, 2, RATE).unwrap())
        .unwrap();
    assert!(!sink.is_running());
    sink.start().unwrap();
    assert!(sink.is_running());
    assert_eq!(sink.finish().unwrap().frames_written, BLOCK as u64);
}

#[test]
fn a_short_stream_below_the_prefill_still_plays_out() {
    let case = "a_short_stream_below_the_prefill_still_plays_out";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    let mut sink = DeviceSink::open_default(RATE, 2, BLOCK).unwrap();
    let mut block = Block::new(BLOCK, 2, RATE).unwrap();
    tone(&mut block, 0);
    sink.write_block(&block).unwrap();
    assert!(!sink.is_running() && sink.prefill_frames() > BLOCK);
    let ev = sink.finish().unwrap();
    assert_eq!((ev.frames_submitted, ev.frames_written), (512, 512));
}

fn example(name: &str) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            exe.ancestors()
                .find(|a| {
                    a.file_name()
                        .is_some_and(|n| n == "debug" || n == "release")
                })
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        })
        .expect("locate the Cargo target directory");
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let path = target.join(profile).join("examples").join(name);
    assert!(path.is_file(), "build examples first: {}", path.display());
    path
}

fn tracks64(driver: &str, args: &[&str], env: &[(&str, &Path)]) -> (i32, String) {
    let mut cmd = Command::new(example("tracks64"));
    cmd.args(args)
        .env_remove("SDL_DYNAMIC_API")
        .env_remove("SDL3_DYNAMIC_API")
        .env("SDL_AUDIO_DRIVER", driver);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    println!("--- tracks64 {args:?} driver={driver}\n{text}");
    (out.status.code().unwrap_or(-1), text)
}

/// Done criterion: 64 tracks, 5 s, p99 render <= 0.5 of a block, live on
/// the device sink with zero real-time allocations and zero xruns.
#[test]
fn tracks64_plays_64_tracks_live_with_no_allocations_or_xruns() {
    let args = [
        "--tracks",
        "64",
        "--seconds",
        "5",
        "--budget-ratio",
        "0.5",
        "--device",
        "default",
    ];
    let (code, text) = tracks64("dummy", &args, &[]);
    assert_eq!(code, 0);
    assert!(text.contains("device driver=dummy"));
    assert!(text.contains("blocks=469 submitted=240128 written=240128"));
    assert!(text.contains("underflows=0 overflows=0 transport=[]"));
    assert!(text.contains("live blocks=469"));
    assert!(text.contains("deadline_misses=0 allocations=0"));
    assert!(text.contains("tracks64: ok tracks=64 effects=192 seconds=5"));
    assert!(text.contains("xruns=0"));

    let (code, text) = tracks64("dummy", &["--seconds", "1", "--device", "hw:1"], &[]);
    assert_eq!(code, 1);
    assert!(text.contains("tracks64: FAIL unsupported device `hw:1`"));
}

/// The device receives exactly the rendered master: SDL's disk driver output
/// equals tracks64's own capture of the requested frames, sample for sample.
#[test]
fn tracks64_device_output_matches_the_rendered_master() {
    let dir = std::env::temp_dir().join(format!("forge-tracks64-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    let capture = dir.join("mix.f32le");
    let disk = dir.join("device.raw");
    let capture_arg = capture.to_str().unwrap();
    let (code, text) = tracks64(
        "disk",
        &[
            "--tracks",
            "8",
            "--seconds",
            "1",
            "--device",
            "default",
            "--capture",
            capture_arg,
        ],
        &[("SDL_AUDIO_DISK_OUTPUT_FILE", &disk)],
    );
    let rendered = fs::read(&capture).unwrap();
    let played = fs::read(&disk).unwrap();
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(code, 0, "{text}");
    assert_eq!(rendered.len(), 48_000 * 8);
    let to_f32 = |b: &[u8], le: bool| -> Vec<f32> {
        b.as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                if le {
                    f32::from_le_bytes(*c)
                } else {
                    f32::from_ne_bytes(*c)
                }
            })
            .collect()
    };
    let rendered = to_f32(&rendered, true);
    let played = to_f32(&played, false);
    // The device may add whole silent frames before the stream starts.
    let lead = played
        .as_chunks::<2>()
        .0
        .iter()
        .position(|f| *f != [0.0, 0.0])
        .expect("device output silent")
        * 2;
    let first = rendered
        .as_chunks::<2>()
        .0
        .iter()
        .position(|f| *f != [0.0, 0.0])
        .unwrap()
        * 2;
    assert_eq!(
        &played[lead..lead + rendered.len() - first],
        &rendered[first..],
        "device stream differs from the rendered master"
    );
}

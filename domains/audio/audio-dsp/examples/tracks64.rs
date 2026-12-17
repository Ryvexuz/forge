use audio_dsp::automation::{AutomationCurve, AutomationPoint, GainAutomation, Interpolation};
use audio_dsp::block::{Block, XorShift64};
use audio_dsp::effect::{BiquadEffect, DelayEffect};
use audio_dsp::graph::{GraphRunner, MixerGraph, NodeKind};
use audio_dsp::processor::{DspError, Processor};
use audio_dsp::sink::{NullSink, Sink};
use std::alloc::{GlobalAlloc, Layout, System};
use std::env;
use std::fs::File;
use std::hint::black_box;
use std::io::{BufWriter, Write};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
struct CountingAllocator;

// SAFETY: Forward each call unchanged to System, counting requests without allocating.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: The caller supplies a valid non-zero layout.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: Same layout contract as alloc.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: All allocations originate from System and the layout is unchanged.
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Free through the original allocator with the caller's layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

struct Config {
    tracks: usize,
    seconds: u64,
    budget_ratio: f64,
    device: Option<String>,
    capture: Option<String>,
}

fn parse_args() -> Result<Config, String> {
    let mut cfg = Config {
        tracks: 64,
        seconds: 60,
        budget_ratio: 0.5,
        device: None,
        capture: None,
    };
    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--tracks" => {
                i += 1;
                let v = args.get(i).ok_or("--tracks requires a value")?;
                cfg.tracks = v.parse().map_err(|_| format!("invalid --tracks: {v}"))?;
            }
            "--seconds" => {
                i += 1;
                let v = args.get(i).ok_or("--seconds requires a value")?;
                cfg.seconds = v.parse().map_err(|_| format!("invalid --seconds: {v}"))?;
            }
            "--budget-ratio" => {
                i += 1;
                let v = args.get(i).ok_or("--budget-ratio requires a value")?;
                cfg.budget_ratio = v
                    .parse()
                    .map_err(|_| format!("invalid --budget-ratio: {v}"))?;
            }
            "--capture" => {
                i += 1;
                cfg.capture = Some(
                    args.get(i)
                        .ok_or("--capture requires a new output path")?
                        .clone(),
                );
            }
            "--device" => {
                i += 1;
                let v = args.get(i).ok_or("--device requires a value")?;
                cfg.device = Some(v.clone());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    Ok(cfg)
}

struct TrackChain {
    biquad: BiquadEffect,
    delay: DelayEffect,
    auto: GainAutomation,
}

impl TrackChain {
    fn prepare(&mut self, sample_rate: u32, max_frames: usize) -> Result<(), DspError> {
        self.biquad.prepare(sample_rate, max_frames)?;
        self.delay.prepare(sample_rate, max_frames)?;
        self.auto.prepare(sample_rate, max_frames)?;
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        self.biquad.process(block)?;
        self.delay.process(block)?;
        self.auto.process(block)?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
type Device = audio_dsp::sink::DeviceSink;
#[cfg(not(target_os = "linux"))]
type Device = NullSink;

/// The live sink plays through the Linux default output only.
#[cfg(target_os = "linux")]
fn open_device(name: &str, rate: u32, channels: usize, block: usize) -> Result<Device, String> {
    if name != "default" {
        return Err(format!("unsupported device `{name}` (only `default`)"));
    }
    Device::open_default(rate, channels, block).map_err(|e| e.to_string())
}

#[cfg(not(target_os = "linux"))]
fn open_device(_: &str, _: u32, _: usize, _: usize) -> Result<Device, String> {
    Err("no device sink".into())
}

fn run(cfg: Config) -> Result<i32, DspError> {
    if cfg.tracks == 0
        || cfg.seconds == 0
        || !cfg.budget_ratio.is_finite()
        || cfg.budget_ratio <= 0.0
    {
        return Err(DspError::InvalidConfig(
            "tracks, seconds, and budget_ratio must be > 0".into(),
        ));
    }

    const SAMPLE_RATE: u32 = 48_000;
    const CHANNELS: usize = 2;
    const BLOCK_FRAMES: usize = 512;

    let total_samples = cfg
        .seconds
        .checked_mul(u64::from(SAMPLE_RATE))
        .ok_or_else(|| DspError::InvalidConfig("duration overflow".into()))?;
    let total_blocks = usize::try_from(total_samples.div_ceil(BLOCK_FRAMES as u64))
        .map_err(|_| DspError::InvalidConfig("block count overflow".into()))?;

    let mut graph = MixerGraph::new();
    let bus_id = graph.add_node("bus0", NodeKind::Bus(0))?;
    let master_id = graph.add_node("master", NodeKind::Master)?;
    graph.add_edge(bus_id, master_id)?;

    let mut track_ids = Vec::with_capacity(cfg.tracks);
    let mut chains = Vec::with_capacity(cfg.tracks);
    for t in 0..cfg.tracks {
        let tid = graph.add_node(format!("track{t}"), NodeKind::Track(t as u32))?;
        graph.add_edge(tid, bus_id)?;
        track_ids.push(tid);

        let biquad =
            BiquadEffect::new(1200.0 + (t as f64) * 35.0, core::f64::consts::FRAC_1_SQRT_2)?;
        let delay = DelayEffect::with_channels(32 + (t % 16), CHANNELS);
        let curve = AutomationCurve::new(vec![
            AutomationPoint {
                sample: 0,
                value: 0.75,
                mode: Interpolation::Linear,
            },
            AutomationPoint {
                sample: total_samples,
                value: 0.5,
                mode: Interpolation::Linear,
            },
        ])?;
        let auto = GainAutomation::new(curve);
        let mut chain = TrackChain {
            biquad,
            delay,
            auto,
        };
        chain.prepare(SAMPLE_RATE, BLOCK_FRAMES)?;
        chains.push(chain);
    }

    let mut runner = GraphRunner::compile(&graph, BLOCK_FRAMES, CHANNELS, SAMPLE_RATE)?;
    let mut master_out = Block::new(BLOCK_FRAMES, CHANNELS, SAMPLE_RATE)?;
    let mut sink = NullSink::with_capacity(SAMPLE_RATE, BLOCK_FRAMES, total_blocks)?;
    // The live sink paces rendering to the device. Render time is measured
    // before the hand-off, so waiting for ring space is not render cost.
    let mut device = match cfg
        .device
        .as_deref()
        .map(|name| open_device(name, SAMPLE_RATE, CHANNELS, BLOCK_FRAMES))
    {
        None => None,
        Some(Ok(device)) => Some(device),
        Some(Err(e)) => {
            println!("tracks64: FAIL {e}");
            return Ok(1);
        }
    };

    // Pre-generate one deterministic stereo seed block per track outside the timed loop.
    let mut rng = XorShift64::new(0x5A17_2026_0207_0064);
    let mut seed_blocks = Vec::with_capacity(cfg.tracks);
    for _ in 0..cfg.tracks {
        let mut blk = Block::new(BLOCK_FRAMES, CHANNELS, SAMPLE_RATE)?;
        for s in blk.samples_mut() {
            *s = rng.next_f32_signed() * 0.25;
        }
        seed_blocks.push(blk);
    }

    let node_count = graph.node_count();
    let mut node_to_chain: Vec<Option<usize>> = vec![None; node_count];
    for (idx, &tid) in track_ids.iter().enumerate() {
        node_to_chain[tid] = Some(idx);
    }

    let sink_error = |e: std::io::Error| DspError::SinkError(e.to_string());
    let mut capture = cfg
        .capture
        .map(File::create_new)
        .transpose()
        .map_err(sink_error)?
        .map(BufWriter::new);
    let mut allocations = 0;
    let mut worst_ns = 0;
    let mut over_budget = 0;
    let mut deadline_misses = 0;
    for index in 0..total_blocks {
        let before = ALLOCATIONS.load(Ordering::Relaxed);
        let start = Instant::now();
        for (idx, &tid) in track_ids.iter().enumerate() {
            let dst = runner.node_block_mut(tid)?;
            dst.samples_mut()
                .copy_from_slice(seed_blocks[idx].samples());
        }
        runner.evaluate_in_place(
            |node_id, block| {
                if let Some(chain_idx) = node_to_chain[node_id] {
                    chains[chain_idx].process(block)?;
                }
                Ok(())
            },
            &mut master_out,
        )?;
        black_box(master_out.samples());
        sink.write_block(&master_out)?;
        let elapsed = start.elapsed();
        sink.record_render_time(elapsed);
        if let Some(device) = &mut device {
            device.write_block(&master_out)?;
        }
        allocations += ALLOCATIONS.load(Ordering::Relaxed) - before;
        let ns = elapsed.as_nanos();
        worst_ns = worst_ns.max(ns);
        if ns as f64 > cfg.budget_ratio * sink.block_duration_ns() {
            over_budget += 1;
        }
        if ns * u128::from(SAMPLE_RATE) >= BLOCK_FRAMES as u128 * 1_000_000_000 {
            deadline_misses += 1;
        }
        // Full-size callbacks, including the last. Export just the requested frames.
        if let Some(out) = &mut capture {
            let remaining = total_samples - (index * BLOCK_FRAMES) as u64;
            let valid = remaining.min(BLOCK_FRAMES as u64) as usize;
            for sample in &master_out.samples()[..valid * CHANNELS] {
                out.write_all(&sample.to_le_bytes()).map_err(sink_error)?;
            }
        }
    }
    if let Some(mut out) = capture {
        out.flush().map_err(sink_error)?;
    }

    let p99 = sink.render_ratio_p99();
    let mode = if device.is_some() { "live" } else { "offline" };
    let mut xruns = sink.xruns();
    let mut device_ok = true;
    if let Some(device) = device {
        let live = live_report(device)?;
        xruns += live.0;
        device_ok = live.1;
    }
    let effects = cfg.tracks * 3;
    println!(
        "{mode} blocks={} rendered_frames={} requested_frames={total_samples} worst_ns={worst_ns} over_budget={over_budget} deadline_misses={deadline_misses} allocations={allocations}",
        sink.blocks_written(),
        sink.frames_written()
    );
    if p99 <= cfg.budget_ratio
        && xruns == 0
        && deadline_misses == 0
        && allocations == 0
        && device_ok
    {
        println!(
            "tracks64: ok tracks={} effects={} seconds={} render_ratio_p99={p99:.6} xruns={xruns}",
            cfg.tracks, effects, cfg.seconds
        );
        Ok(0)
    } else {
        println!(
            "tracks64: FAIL budget ratio_p99={p99:.6} budget={:.6} xruns={xruns}",
            cfg.budget_ratio
        );
        Ok(1)
    }
}

/// Drains the device and prints its evidence. Returns the device xruns
/// (callbacks that found the ring short) and whether every frame reached SDL.
#[cfg(target_os = "linux")]
fn live_report(device: Device) -> Result<(u64, bool), DspError> {
    let blocks = device.blocks_written();
    let prefill = device.prefill_frames();
    let ev = device.finish()?;
    let transport = ev.transport_continuity();
    println!(
        "device driver={} name={:?} device_rate={} device_buffer_frames={} prefill_frames={prefill} blocks={blocks} submitted={} written={} callbacks={} underflows={} overflows={} transport={:?}",
        ev.driver,
        ev.device,
        ev.device_rate,
        ev.device_buffer_frames,
        ev.frames_submitted,
        ev.frames_written,
        ev.callbacks,
        ev.ring_underflows,
        ev.ring_overflows,
        transport.faults
    );
    Ok((
        ev.ring_underflows,
        transport.is_clean() && ev.frames_written == ev.frames_submitted,
    ))
}

#[cfg(not(target_os = "linux"))]
fn live_report(_: Device) -> Result<(u64, bool), DspError> {
    Ok((0, false))
}

fn main() {
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tracks64: FAIL {e}");
            process::exit(1);
        }
    };
    match run(cfg) {
        Ok(code) => process::exit(code),
        Err(e) => {
            eprintln!("tracks64: FAIL {e}");
            process::exit(1);
        }
    }
}

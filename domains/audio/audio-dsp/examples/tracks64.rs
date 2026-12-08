use audio_dsp::automation::{AutomationCurve, AutomationPoint, GainAutomation, Interpolation};
use audio_dsp::block::{Block, XorShift64};
use audio_dsp::effect::{BiquadEffect, DelayEffect};
use audio_dsp::graph::{GraphRunner, MixerGraph, NodeKind};
use audio_dsp::processor::{DspError, Processor};
use audio_dsp::sink::{NullSink, Sink};
use std::env;
use std::hint::black_box;
use std::process;
use std::time::Instant;

struct Config {
    tracks: usize,
    seconds: u64,
    budget_ratio: f64,
    device: Option<String>,
}

fn parse_args() -> Result<Config, String> {
    let mut cfg = Config {
        tracks: 64,
        seconds: 60,
        budget_ratio: 0.5,
        device: None,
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

fn run(cfg: Config) -> Result<i32, DspError> {
    if cfg.device.is_some() {
        println!("tracks64: FAIL no device sink");
        return Ok(1);
    }
    if cfg.tracks == 0 || cfg.seconds == 0 || !cfg.budget_ratio.is_finite() || cfg.budget_ratio <= 0.0
    {
        return Err(DspError::InvalidConfig(
            "tracks, seconds, and budget_ratio must be > 0".into(),
        ));
    }

    const SAMPLE_RATE: u32 = 48_000;
    const CHANNELS: usize = 2;
    const BLOCK_FRAMES: usize = 512;

    let total_samples = cfg.seconds * u64::from(SAMPLE_RATE);
    let total_blocks = (total_samples / BLOCK_FRAMES as u64) as usize;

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

        let biquad = BiquadEffect::new(
            1200.0 + (t as f64) * 35.0,
            core::f64::consts::FRAC_1_SQRT_2,
        )?;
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

    for _ in 0..total_blocks {
        let start = Instant::now();
        for (idx, &tid) in track_ids.iter().enumerate() {
            let dst = runner.node_block_mut(tid)?;
            dst.samples_mut().copy_from_slice(seed_blocks[idx].samples());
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
        sink.record_render_time(start.elapsed());
    }

    let p99 = sink.render_ratio_p99();
    let xruns = sink.xruns();
    let effects = cfg.tracks * 3;
    if p99 <= cfg.budget_ratio && xruns == 0 {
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

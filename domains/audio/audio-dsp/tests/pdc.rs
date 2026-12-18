//! Plugin delay compensation: exact impulse alignment, multi-master DAG
//! compensation, reset of residual tails, rejection paths and a
//! zero-allocation real-time loop.

use audio_dsp::block::{Block, XorShift64};
use audio_dsp::graph::{GraphRunner, MixerGraph, NodeId, NodeKind};
use audio_dsp::pdc::{CompensatedEdge, DelayCompensatedRunner, plan_delay_compensation};
use audio_dsp::processor::DspError;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

// Per-thread allocation counter so parallel tests do not disturb each other.
thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn count_allocation() {
    let _ = ALLOCATIONS.try_with(|c| c.set(c.get() + 1));
}

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;
struct Counting;

// SAFETY: Forwards every call unchanged to System and only counts requests.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_allocation();
        // SAFETY: Caller upholds the layout contract.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count_allocation();
        // SAFETY: Caller upholds the layout contract.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count_allocation();
        // SAFETY: ptr came from System with this layout.
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: ptr came from System with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

const RATE: u32 = 48_000;
const FRAMES: usize = 64;
const CHANNELS: usize = 2;

/// Test node processor: a real `latency`-frame delay followed by a gain.
struct LatentGain {
    ring: Vec<f32>,
    pos: usize,
    gain: f32,
}

impl LatentGain {
    fn new(latency: usize, gain: f32) -> Self {
        Self {
            ring: vec![0.0; latency * CHANNELS],
            pos: 0,
            gain,
        }
    }

    fn process(&mut self, block: &mut Block) {
        for s in block.samples_mut() {
            if !self.ring.is_empty() {
                let delayed = self.ring[self.pos];
                self.ring[self.pos] = *s;
                self.pos = (self.pos + 1) % self.ring.len();
                *s = delayed;
            }
            *s *= self.gain;
        }
    }

    fn reset(&mut self) {
        self.ring.fill(0.0);
        self.pos = 0;
    }
}

fn processors(latencies: &[usize], gains: &[f32]) -> Vec<LatentGain> {
    latencies
        .iter()
        .zip(gains)
        .map(|(&l, &g)| LatentGain::new(l, g))
        .collect()
}

fn frame(samples: &[f32], f: usize) -> (f32, f32) {
    (samples[f * CHANNELS], samples[f * CHANNELS + 1])
}

/// Track -> Master (0 latency) and Track -> Bus (137 latency) -> Master.
fn diamond() -> (MixerGraph, NodeId, NodeId, NodeId) {
    let mut g = MixerGraph::new();
    let track = g.add_node("track", NodeKind::Track(0)).unwrap();
    let bus = g.add_node("wet_bus", NodeKind::Bus(0)).unwrap();
    let master = g.add_node("master", NodeKind::Master).unwrap();
    g.add_edge(track, master).unwrap();
    g.add_edge(track, bus).unwrap();
    g.add_edge(bus, master).unwrap();
    (g, track, bus, master)
}

#[test]
fn wet_dry_diamond_impulse_is_aligned_by_compensation() {
    const BLOCKS: usize = 5;
    const IMPULSE_AT: usize = 5;
    let (graph, track, bus, master) = diamond();
    let latencies = [0, 137, 0];

    let plan = graph.plan_delay_compensation(&latencies).unwrap();
    assert_eq!(plan.total_latency(), 137);
    assert_eq!(plan.arrival(master), Some(137));
    assert_eq!(plan.edge_delay(track, master), Some(137));
    assert_eq!(plan.edge_delay(track, bus), Some(0));
    assert_eq!(plan.edge_delay(bus, master), Some(0));
    assert_eq!(plan.master_pad(master), Some(0));
    assert_eq!(plan.master_pad(bus), None);

    let feed = |block: &mut Block, b: usize| {
        block.clear();
        if b == 0 {
            *block.sample_mut(IMPULSE_AT, 0).unwrap() = 1.0;
            *block.sample_mut(IMPULSE_AT, 1).unwrap() = -0.5;
        }
    };

    // Compensated run.
    let mut runner =
        DelayCompensatedRunner::compile(&graph, &plan, FRAMES, CHANNELS, RATE, 1 << 16).unwrap();
    assert_eq!(runner.plan(), &plan);
    let mut procs = processors(&latencies, &[1.0, 1.0, 1.0]);
    let mut out = Block::new(FRAMES, CHANNELS, RATE).unwrap();
    let mut compensated = Vec::new();
    for b in 0..BLOCKS {
        feed(runner.node_block_mut(track).unwrap(), b);
        runner
            .evaluate_in_place(
                |id, blk| {
                    procs[id].process(blk);
                    Ok(())
                },
                &mut out,
            )
            .unwrap();
        compensated.extend_from_slice(out.samples());
    }

    // Uncompensated reference through the existing GraphRunner.
    let mut plain = GraphRunner::compile(&graph, FRAMES, CHANNELS, RATE).unwrap();
    let mut procs = processors(&latencies, &[1.0, 1.0, 1.0]);
    let mut uncompensated = Vec::new();
    for b in 0..BLOCKS {
        feed(plain.node_block_mut(track).unwrap(), b);
        plain
            .evaluate_in_place(
                |id, blk| {
                    procs[id].process(blk);
                    Ok(())
                },
                &mut out,
            )
            .unwrap();
        uncompensated.extend_from_slice(out.samples());
    }

    let aligned = IMPULSE_AT + 137;
    assert_eq!(aligned, 142);
    for f in 0..FRAMES * BLOCKS {
        let expect_comp = if f == aligned {
            (2.0, -1.0)
        } else {
            (0.0, 0.0)
        };
        assert_eq!(frame(&compensated, f), expect_comp, "compensated frame {f}");
        let expect_plain = if f == IMPULSE_AT || f == aligned {
            (1.0, -0.5)
        } else {
            (0.0, 0.0)
        };
        assert_eq!(
            frame(&uncompensated, f),
            expect_plain,
            "uncompensated frame {f}"
        );
    }
}

struct MultiMaster {
    graph: MixerGraph,
    tracks: [NodeId; 3],
    buses: [NodeId; 3],
    masters: [NodeId; 2],
    latencies: Vec<usize>,
    gains: Vec<f32>,
}

/// Asymmetric three-bus, two-master DAG whose compensated latency is 140 frames.
fn multi_master() -> MultiMaster {
    let mut g = MixerGraph::new();
    // Add Masters first so IDs run against dependency order.
    let m0 = g.add_node("main", NodeKind::Master).unwrap();
    let m1 = g.add_node("monitor", NodeKind::Master).unwrap();
    let t0 = g.add_node("t0", NodeKind::Track(0)).unwrap();
    let t1 = g.add_node("t1", NodeKind::Track(1)).unwrap();
    let t2 = g.add_node("t2", NodeKind::Track(2)).unwrap();
    let b0 = g.add_node("b0", NodeKind::Bus(0)).unwrap();
    let b1 = g.add_node("b1", NodeKind::Bus(1)).unwrap();
    let b2 = g.add_node("b2", NodeKind::Bus(2)).unwrap();
    for (from, to) in [
        (t0, b0),
        (t1, b0),
        (t0, b1),
        (b0, b2),
        (b1, m0),
        (b2, m0),
        (t2, m1),
        (b2, m1),
        (t1, m1),
    ] {
        g.add_edge(from, to).unwrap();
    }
    let mut latencies = vec![0; g.node_count()];
    let mut gains = vec![1.0; g.node_count()];
    for (id, lat, gain) in [
        (m0, 40, 0.5),
        (m1, 5, 2.0),
        (t0, 0, 1.0),
        (t1, 3, 0.25),
        (t2, 0, 4.0),
        (b0, 40, 0.5),
        (b1, 100, 2.0),
        (b2, 7, 0.125),
    ] {
        latencies[id] = lat;
        gains[id] = gain;
    }
    MultiMaster {
        graph: g,
        tracks: [t0, t1, t2],
        buses: [b0, b1, b2],
        masters: [m0, m1],
        latencies,
        gains,
    }
}

fn fill_noise(block: &mut Block, rng: &mut XorShift64) {
    for s in block.samples_mut() {
        *s = rng.next_f32_signed();
    }
}

#[test]
fn multi_master_dag_matches_zero_latency_reference_shifted_by_total_latency() {
    const BLOCKS: usize = 10;
    const NOISE_BLOCKS: usize = 3;
    let mm = multi_master();
    let [t0, t1, t2] = mm.tracks;
    let [b0, b1, b2] = mm.buses;
    let [m0, m1] = mm.masters;

    let plan = plan_delay_compensation(&mm.graph, &mm.latencies).unwrap();
    assert_eq!(plan.total_latency(), 140);
    assert_eq!(plan.arrival(b0), Some(3));
    assert_eq!(plan.arrival(b2), Some(43));
    assert_eq!(plan.arrival(m0), Some(100));
    assert_eq!(plan.arrival(m1), Some(50));
    for (from, to, delay) in [
        (t0, b0, 3),
        (t1, b0, 0),
        (t0, b1, 0),
        (b0, b2, 0),
        (b1, m0, 0),
        (b2, m0, 50),
        (t2, m1, 50),
        (b2, m1, 0),
        (t1, m1, 47),
    ] {
        assert_eq!(plan.edge_delay(from, to), Some(delay), "edge {from}->{to}");
    }
    assert_eq!(plan.edge_delay(t2, m0), None);
    assert_eq!(plan.masters(), &[m0, m1]);
    assert_eq!(plan.master_pad(m0), Some(0));
    assert_eq!(plan.master_pad(m1), Some(85));
    assert_eq!(
        plan.incoming(m1),
        &[
            CompensatedEdge {
                from: t2,
                to: m1,
                delay: 50
            },
            CompensatedEdge {
                from: b2,
                to: m1,
                delay: 0
            },
            CompensatedEdge {
                from: t1,
                to: m1,
                delay: 47
            },
        ]
    );

    // Same input through the compensated runner (real latencies) and through
    // GraphRunner with the same gains but zero latency.
    let mut runner =
        DelayCompensatedRunner::compile(&mm.graph, &plan, FRAMES, CHANNELS, RATE, 1 << 16).unwrap();
    let mut procs = processors(&mm.latencies, &mm.gains);
    let mut reference = GraphRunner::compile(&mm.graph, FRAMES, CHANNELS, RATE).unwrap();
    let zero = vec![0; mm.latencies.len()];
    let mut ref_procs = processors(&zero, &mm.gains);

    let mut out = Block::new(FRAMES, CHANNELS, RATE).unwrap();
    let mut got = Vec::new();
    let mut expected = Vec::new();
    let mut rng_a = XorShift64::new(0x6A8_0004);
    let mut rng_b = XorShift64::new(0x6A8_0004);
    for b in 0..BLOCKS {
        for &t in &mm.tracks {
            let blk = runner.node_block_mut(t).unwrap();
            let ref_blk = reference.node_block_mut(t).unwrap();
            if b < NOISE_BLOCKS {
                fill_noise(blk, &mut rng_a);
                fill_noise(ref_blk, &mut rng_b);
            } else {
                blk.clear();
                ref_blk.clear();
            }
        }
        runner
            .evaluate_in_place(
                |id, blk| {
                    procs[id].process(blk);
                    Ok(())
                },
                &mut out,
            )
            .unwrap();
        got.extend_from_slice(out.samples());
        reference
            .evaluate_in_place(
                |id, blk| {
                    ref_procs[id].process(blk);
                    Ok(())
                },
                &mut out,
            )
            .unwrap();
        expected.extend_from_slice(out.samples());
    }

    let shift = 140 * CHANNELS;
    assert!(
        got[..shift].iter().all(|&s| s == 0.0),
        "output before total latency"
    );
    assert_eq!(&got[shift..], &expected[..expected.len() - shift]);
    assert!(
        expected[..NOISE_BLOCKS * FRAMES * CHANNELS]
            .iter()
            .any(|&s| s != 0.0)
    );
    assert!(
        expected[NOISE_BLOCKS * FRAMES * CHANNELS..]
            .iter()
            .all(|&s| s == 0.0)
    );
}

#[test]
fn reset_clears_residual_tails() {
    let mm = multi_master();
    let plan = mm.graph.plan_delay_compensation(&mm.latencies).unwrap();
    let mut out = Block::new(FRAMES, CHANNELS, RATE).unwrap();

    // Two identical runners loaded with the same in-flight signal.
    let mut make = || {
        let mut runner =
            DelayCompensatedRunner::compile(&mm.graph, &plan, FRAMES, CHANNELS, RATE, 1 << 16)
                .unwrap();
        let mut procs = processors(&mm.latencies, &mm.gains);
        let mut rng = XorShift64::new(7);
        for _ in 0..2 {
            for &t in &mm.tracks {
                fill_noise(runner.node_block_mut(t).unwrap(), &mut rng);
            }
            runner
                .evaluate_in_place(
                    |id, blk| {
                        procs[id].process(blk);
                        Ok(())
                    },
                    &mut out,
                )
                .unwrap();
        }
        // Only the test-side node processors forget their state here.
        for p in &mut procs {
            p.reset();
        }
        (runner, procs)
    };
    let (mut kept, mut kept_procs) = make();
    let (mut cleared, mut cleared_procs) = make();
    cleared.reset();

    let mut silent_run = |runner: &mut DelayCompensatedRunner, procs: &mut [LatentGain]| {
        let mut energy = Vec::new();
        for _ in 0..4 {
            for &t in &mm.tracks {
                runner.node_block_mut(t).unwrap().clear();
            }
            runner
                .evaluate_in_place(
                    |id, blk| {
                        procs[id].process(blk);
                        Ok(())
                    },
                    &mut out,
                )
                .unwrap();
            energy.extend_from_slice(out.samples());
        }
        energy
    };
    let tail = silent_run(&mut kept, &mut kept_procs);
    assert!(
        tail.iter().any(|&s| s != 0.0),
        "without reset the compensation delay lines still hold signal"
    );
    let after_reset = silent_run(&mut cleared, &mut cleared_procs);
    assert!(
        after_reset.iter().all(|&s| s == 0.0),
        "reset left a residual tail"
    );
}

#[test]
fn sixty_four_track_mixed_latency_loop_never_allocates() {
    const TRACKS: usize = 64;
    const BUSES: usize = 4;
    const BLOCKS: usize = 200;
    let mut g = MixerGraph::new();
    let master = g.add_node("master", NodeKind::Master).unwrap();
    let buses: Vec<NodeId> = (0..BUSES)
        .map(|b| {
            let id = g
                .add_node(format!("bus{b}"), NodeKind::Bus(b as u32))
                .unwrap();
            g.add_edge(id, master).unwrap();
            id
        })
        .collect();
    let tracks: Vec<NodeId> = (0..TRACKS)
        .map(|t| {
            let id = g
                .add_node(format!("trk{t}"), NodeKind::Track(t as u32))
                .unwrap();
            g.add_edge(id, buses[t % BUSES]).unwrap();
            if t % 5 == 0 {
                // Parallel dry send straight to the master.
                g.add_edge(id, master).unwrap();
            }
            id
        })
        .collect();
    let mut latencies = vec![0; g.node_count()];
    for (i, &t) in tracks.iter().enumerate() {
        latencies[t] = (i * 37) % 211;
    }
    for (i, &b) in buses.iter().enumerate() {
        latencies[b] = [0, 64, 129, 512][i];
    }
    let gains = vec![0.5; g.node_count()];

    let plan = g.plan_delay_compensation(&latencies).unwrap();
    assert!(plan.edges().iter().filter(|e| e.delay > 0).count() > TRACKS / 2);
    let total = plan.total_latency();
    assert!(total > FRAMES);
    let mut runner =
        DelayCompensatedRunner::compile(&g, &plan, FRAMES, CHANNELS, RATE, 1 << 20).unwrap();
    let mut procs = processors(&latencies, &gains);
    let mut reference = GraphRunner::compile(&g, FRAMES, CHANNELS, RATE).unwrap();
    let mut ref_procs = processors(&vec![0; latencies.len()], &gains);

    let mut out = Block::new(FRAMES, CHANNELS, RATE).unwrap();
    let mut got = Vec::with_capacity(BLOCKS * FRAMES * CHANNELS);
    let mut expected = Vec::with_capacity(BLOCKS * FRAMES * CHANNELS);
    let mut rng_a = XorShift64::new(64);
    let mut rng_b = XorShift64::new(64);

    // The counter must observe real allocations on this thread.
    let probe = allocations();
    drop(std::hint::black_box(Vec::<f32>::with_capacity(16)));
    assert!(allocations() > probe, "allocation counter is not active");

    let before = allocations();
    for _ in 0..BLOCKS {
        for &t in &tracks {
            fill_noise(runner.node_block_mut(t).unwrap(), &mut rng_a);
        }
        runner
            .evaluate_in_place(
                |id, blk| {
                    procs[id].process(blk);
                    Ok(())
                },
                &mut out,
            )
            .unwrap();
        got.extend_from_slice(out.samples());
    }
    let allocated = allocations() - before;
    assert_eq!(
        allocated, 0,
        "evaluate_in_place allocated {allocated} times"
    );
    assert_eq!(got.len(), BLOCKS * FRAMES * CHANNELS);

    for _ in 0..BLOCKS {
        for &t in &tracks {
            fill_noise(reference.node_block_mut(t).unwrap(), &mut rng_b);
        }
        reference
            .evaluate_in_place(
                |id, blk| {
                    ref_procs[id].process(blk);
                    Ok(())
                },
                &mut out,
            )
            .unwrap();
        expected.extend_from_slice(out.samples());
    }
    let shift = total * CHANNELS;
    assert!(got[..shift].iter().all(|&s| s == 0.0));
    assert_eq!(&got[shift..], &expected[..expected.len() - shift]);
}

fn is_invalid_config(r: &Result<impl std::fmt::Debug, DspError>) -> bool {
    matches!(r, Err(DspError::InvalidConfig(_)))
}

#[test]
fn planner_rejects_bad_inputs() {
    let (graph, track, bus, master) = diamond();

    // Latency slice length mismatch.
    assert!(is_invalid_config(&graph.plan_delay_compensation(&[0, 0])));
    assert!(is_invalid_config(&graph.plan_delay_compensation(&[0; 4])));

    // Cycle.
    let mut cyclic = graph.clone();
    cyclic.add_edge(master, track).unwrap();
    assert!(matches!(
        cyclic.plan_delay_compensation(&[0; 3]),
        Err(DspError::CycleDetected { ref nodes }) if nodes.len() == 3
    ));

    // No Master.
    let mut no_master = MixerGraph::new();
    let a = no_master.add_node("a", NodeKind::Track(0)).unwrap();
    let b = no_master.add_node("b", NodeKind::Bus(0)).unwrap();
    no_master.add_edge(a, b).unwrap();
    assert!(is_invalid_config(
        &no_master.plan_delay_compensation(&[0, 0])
    ));

    // usize overflow along a path: track arrives at the bus with usize::MAX,
    // and the bus's own latency pushes it past the limit.
    let mut lat = [0; 3];
    lat[track] = usize::MAX;
    lat[bus] = 1;
    assert!(is_invalid_config(&graph.plan_delay_compensation(&lat)));
    // Overflow on the Master's own latency.
    lat[track] = 0;
    lat[bus] = usize::MAX;
    lat[master] = 1;
    assert!(is_invalid_config(&graph.plan_delay_compensation(&lat)));
    // usize::MAX itself is representable when nothing is added to it.
    lat[master] = 0;
    let plan = graph.plan_delay_compensation(&lat).unwrap();
    assert_eq!(plan.total_latency(), usize::MAX);
    assert_eq!(plan.edge_delay(track, master), Some(usize::MAX));
}

#[test]
fn runner_rejects_budget_overflow_and_block_mismatch_before_allocating() {
    let (graph, track, bus, _master) = diamond();
    let plan = graph.plan_delay_compensation(&[0, 137, 0]).unwrap();

    // Exactly 137 frames x 2 channels of ring storage is needed.
    assert!(DelayCompensatedRunner::compile(&graph, &plan, FRAMES, CHANNELS, RATE, 274).is_ok());
    assert!(is_invalid_config(&DelayCompensatedRunner::compile(
        &graph, &plan, FRAMES, CHANNELS, RATE, 273
    )));

    // Huge delays: 2^60 frames x 2 ch of f32 exceeds isize::MAX bytes, so it is
    // rejected even with an unlimited budget instead of attempting the allocation.
    let mut lat = [0; 3];
    lat[bus] = 1 << 60;
    let huge = graph.plan_delay_compensation(&lat).unwrap();
    assert!(is_invalid_config(&DelayCompensatedRunner::compile(
        &graph,
        &huge,
        FRAMES,
        CHANNELS,
        RATE,
        usize::MAX
    )));
    lat[bus] = usize::MAX / 2;
    let huge = graph.plan_delay_compensation(&lat).unwrap();
    let before = allocations();
    let err = DelayCompensatedRunner::compile(&graph, &huge, FRAMES, 4, RATE, usize::MAX);
    assert!(is_invalid_config(&err));
    // Only the error message may have been allocated.
    assert!(allocations() - before <= 2);

    // Block geometry overflow and invalid formats.
    assert!(is_invalid_config(&DelayCompensatedRunner::compile(
        &graph,
        &plan,
        usize::MAX,
        CHANNELS,
        RATE,
        1 << 16
    )));
    assert!(is_invalid_config(&DelayCompensatedRunner::compile(
        &graph,
        &plan,
        FRAMES,
        0,
        RATE,
        1 << 16
    )));
    assert!(is_invalid_config(&DelayCompensatedRunner::compile(
        &graph,
        &plan,
        FRAMES,
        CHANNELS,
        0,
        1 << 16
    )));

    // Plan built for a different graph.
    let mm = multi_master();
    let other = mm.graph.plan_delay_compensation(&mm.latencies).unwrap();
    assert!(is_invalid_config(&DelayCompensatedRunner::compile(
        &graph,
        &other,
        FRAMES,
        CHANNELS,
        RATE,
        1 << 16
    )));
    let mut rewired = MixerGraph::new();
    let x = rewired.add_node("x", NodeKind::Track(0)).unwrap();
    let y = rewired.add_node("y", NodeKind::Bus(0)).unwrap();
    let z = rewired.add_node("z", NodeKind::Master).unwrap();
    rewired.add_edge(x, z).unwrap();
    rewired.add_edge(y, z).unwrap();
    assert!(is_invalid_config(&DelayCompensatedRunner::compile(
        &rewired,
        &plan,
        FRAMES,
        CHANNELS,
        RATE,
        1 << 16
    )));

    // Block mismatches at evaluation time.
    let mut runner =
        DelayCompensatedRunner::compile(&graph, &plan, FRAMES, CHANNELS, RATE, 1 << 16).unwrap();
    let ok = |_: NodeId, _: &mut Block| Ok(());
    for bad in [
        Block::new(FRAMES + 1, CHANNELS, RATE).unwrap(),
        Block::new(FRAMES, 1, RATE).unwrap(),
        Block::new(FRAMES, CHANNELS, 44_100).unwrap(),
    ] {
        let mut bad = bad;
        assert!(matches!(
            runner.evaluate_in_place(ok, &mut bad),
            Err(DspError::BlockMismatch(_))
        ));
    }
    let mut out = Block::new(FRAMES, CHANNELS, RATE).unwrap();
    *runner.node_block_mut(track).unwrap() = Block::new(FRAMES / 2, CHANNELS, RATE).unwrap();
    assert!(matches!(
        runner.evaluate_in_place(ok, &mut out),
        Err(DspError::BlockMismatch(_))
    ));
    *runner.node_block_mut(track).unwrap() = Block::new(FRAMES, CHANNELS, RATE).unwrap();
    let resize = |id: NodeId, blk: &mut Block| {
        if id == bus {
            *blk = Block::new(FRAMES, 1, RATE)?;
        }
        Ok(())
    };
    assert!(matches!(
        runner.evaluate_in_place(resize, &mut out),
        Err(DspError::BlockMismatch(_))
    ));
    assert!(matches!(
        runner.node_block_mut(99),
        Err(DspError::UnknownNode(_))
    ));
}

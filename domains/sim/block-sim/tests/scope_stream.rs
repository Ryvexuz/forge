//! Streaming scope rows from the RK4 solver without retaining a trace.
//!
//! This binary installs a counting global allocator so the constant-space
//! test can measure the peak live allocation of a streamed run. Counters are
//! per thread, so tests running in parallel do not disturb the measurement.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ops::ControlFlow;

use block_sim::graph_bridge::{self as gb, CompiledGraph, GraphTrace};
use block_sim::{BlockDiagram, BlockKind, ScopeRow, SimError, SimTrace, StreamEnd};
use nodegraph::graph::{Graph, NodeId, Position};
use nodegraph::kind::KindRegistry;
use nodegraph::value::Value::{self, F64, Int, Text};

const MAX_BLOCKS: usize = 512;

struct Counting;

thread_local! {
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

fn grow(bytes: usize) {
    let _ = LIVE.try_with(|live| {
        let now = live.get() + bytes;
        live.set(now);
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(now)));
    });
}

fn shrink(bytes: usize) {
    // A block freed on another thread than it was allocated on saturates
    // instead of wrapping; measured runs stay on one thread.
    let _ = LIVE.try_with(|live| live.set(live.get().saturating_sub(bytes)));
}

// SAFETY: every call forwards to `System` with the caller's layout and only
// updates plain thread-local counters, which never allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged from the caller's contract.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grow(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged from the caller's contract.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            grow(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged from the caller's contract.
        unsafe { System.dealloc(ptr, layout) };
        shrink(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged from the caller's contract.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            shrink(layout.size());
            grow(new_size);
        }
        p
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Run `f` and return its result with the peak bytes it held live on this
/// thread above the live bytes at entry.
fn peak_live<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = LIVE.with(Cell::get);
    PEAK.with(|p| p.set(base));
    let out = f();
    (out, PEAK.with(Cell::get) - base)
}

/// The two-scope diagram from `tests/graph_bridge.rs`: a lag of a constant
/// 4 and the integral of the lag.
const TWO_SCOPE: &str = "schema=1
kind=graph
nodes
0,block.constant,0,0,value=4
1,block.first_order_lag,120,0,tau=0.5;init=0
2,block.integrator,240,0,init=0
3,block.scope,360,0,label=lag
4,block.scope,360,80,label=area
edges
0.out,1.in
1.out,2.in
1.out,3.in
2.out,4.in
";

#[derive(Debug, PartialEq)]
struct Row {
    step: usize,
    t: f64,
    values: Vec<f64>,
}

impl From<ScopeRow<'_>> for Row {
    fn from(r: ScopeRow<'_>) -> Self {
        Self {
            step: r.step,
            t: r.t,
            values: r.values.to_vec(),
        }
    }
}

fn collect_graph(g: &CompiledGraph, dt: f64, steps: usize) -> (Vec<Row>, StreamEnd) {
    let mut rows = Vec::new();
    let end = g
        .stream_rk4(dt, steps, |r| {
            rows.push(Row::from(r));
            ControlFlow::Continue(())
        })
        .unwrap();
    (rows, end)
}

fn collect_diagram(d: &BlockDiagram, dt: f64, steps: usize) -> (Vec<Row>, StreamEnd) {
    let mut rows = Vec::new();
    let end = d
        .stream_rk4(dt, steps, |r| {
            rows.push(Row::from(r));
            ControlFlow::Continue(())
        })
        .unwrap();
    (rows, end)
}

/// Every streamed row equals the batch graph trace bit for bit.
fn assert_graph_parity(rows: &[Row], trace: &GraphTrace) {
    assert_eq!(rows.len(), trace.times.len());
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.step, i);
        assert_eq!(row.t.to_bits(), trace.times[i].to_bits(), "t at {i}");
        assert_eq!(row.values.len(), trace.channels.len());
        for (v, c) in row.values.iter().zip(&trace.channels) {
            assert_eq!(v.to_bits(), c.values[i].to_bits(), "{} at {i}", c.label);
        }
    }
}

/// Every streamed row equals the batch diagram trace bit for bit.
fn assert_diagram_parity(rows: &[Row], trace: &SimTrace) {
    assert_eq!(rows.len(), trace.times.len());
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.step, i);
        assert_eq!(row.t.to_bits(), trace.times[i].to_bits(), "t at {i}");
        assert_eq!(row.values.len(), trace.scope_samples.len());
        for (s, (v, samples)) in row.values.iter().zip(&trace.scope_samples).enumerate() {
            assert_eq!(v.to_bits(), samples[i].1.to_bits(), "scope {s} at {i}");
        }
    }
}

#[test]
fn two_scope_diagram_streams_every_row_bitwise_equal_to_batch() {
    let g = gb::compile_text(TWO_SCOPE, MAX_BLOCKS).unwrap();
    let (rows, end) = collect_graph(&g, 0.001, 1000);
    assert_eq!(end, StreamEnd::Completed { rows: 1001 });
    assert_eq!(rows.len(), 1001);
    let trace = g.simulate_rk4(0.001, 1000).unwrap();
    assert_graph_parity(&rows, &trace);

    let last = &rows[1000];
    assert_eq!(last.t, 1000. * 0.001);
    let lag = 4. * (1. - (-2f64).exp());
    let area = 4. - 2. * (1. - (-2f64).exp());
    assert!(
        (last.values[0] - lag).abs() < 1e-9,
        "lag {}",
        last.values[0]
    );
    assert!(
        (last.values[1] - area).abs() < 1e-9,
        "area {}",
        last.values[1]
    );
    assert_eq!(rows[0].values, [0., 0.]);

    // The underlying diagram streams the same rows.
    let (diagram_rows, _) = collect_diagram(g.diagram(), 0.001, 1000);
    assert_eq!(diagram_rows, rows);
    // The batch CSV is unchanged by the shared solver.
    assert!(trace.to_csv().starts_with("t_s,lag,area\n0,0,0\n"));
}

struct Builder {
    registry: KindRegistry,
    graph: Graph,
}

impl Builder {
    fn new() -> Self {
        let mut registry = KindRegistry::new();
        gb::register_kinds(&mut registry).unwrap();
        Self {
            registry,
            graph: Graph::new(),
        }
    }

    fn block(&mut self, kind: &str, params: &[Value], inputs: &[(&str, NodeId)]) -> NodeId {
        let x = self.graph.node_count() as f32 * 120.;
        let id = self
            .graph
            .add_node(&self.registry, kind, params.to_vec(), Position { x, y: 0. })
            .unwrap();
        for &(port, from) in inputs {
            self.graph.connect(from, "out", id, port).unwrap();
        }
        id
    }
}

const MOTOR: [Value; 6] = [
    F64(1.0),
    F64(0.01),
    F64(0.1),
    F64(0.1),
    F64(0.002),
    F64(0.004),
];

/// Step 0 -> 100 rad/s, PID on the speed error, DC motor fed back by tag 1.
fn pid_motor_graph() -> CompiledGraph {
    let mut b = Builder::new();
    let sp = b.block(gb::STEP, &[F64(0.), F64(0.), F64(100.)], &[]);
    let w_fb = b.block(gb::FROM, &[Int(1)], &[]);
    let err = b.block(gb::SUM_DIFF, &[], &[("pos", sp), ("neg", w_fb)]);
    let pid = b.block(
        gb::PID,
        &[F64(1.2), F64(1.8), F64(0.02), F64(48.)],
        &[("error", err)],
    );
    let m = b.block(gb::DC_MOTOR, &MOTOR, &[("voltage", pid)]);
    b.block(gb::GOTO, &[Int(1)], &[("in", m)]);
    b.block(gb::SCOPE, &[Text("omega".into())], &[("in", m)]);
    b.block(gb::SCOPE, &[Text("volts".into())], &[("in", pid)]);
    // Go through canonical text so the stream runs on a reopened document.
    let text = nodegraph::format::write(&b.graph).unwrap();
    gb::compile_text(&text, MAX_BLOCKS).unwrap()
}

#[test]
fn closed_loop_pid_motor_streams_bitwise_equal_to_batch() {
    let g = pid_motor_graph();
    let (rows, end) = collect_graph(&g, 0.001, 3000);
    assert_eq!(end, StreamEnd::Completed { rows: 3001 });
    let trace = g.simulate_rk4(0.001, 3000).unwrap();
    assert_graph_parity(&rows, &trace);
    assert!(
        (rows[3000].values[0] - 100.).abs() < 1.,
        "{}",
        rows[3000].values[0]
    );
    // The PID saturates at the start, so the anti-windup branch is exercised.
    assert_eq!(rows[0].values[1], 48.);

    // Same parity for a hand-built diagram, scope order = block order.
    let mut d = BlockDiagram::new(MAX_BLOCKS);
    let sp = d
        .add_block(BlockKind::Step {
            t_step: 0.,
            low: 0.,
            high: 100.,
        })
        .unwrap();
    let err = d.add_block(BlockKind::SumDiff { pos: sp, neg: 3 }).unwrap();
    let pid = d
        .add_block(BlockKind::Pid {
            err_in: err,
            kp: 1.2,
            ki: 1.8,
            kd: 0.02,
            max_out: 48.,
        })
        .unwrap();
    let m = d
        .add_block(BlockKind::DcMotor {
            voltage_in: pid,
            r: 1.0,
            l: 0.01,
            kt: 0.1,
            ke: 0.1,
            j: 0.002,
            b: 0.004,
        })
        .unwrap();
    d.add_block(BlockKind::Scope { input: m }).unwrap();
    d.add_block(BlockKind::Scope { input: pid }).unwrap();
    let (hand_rows, end) = collect_diagram(&d, 0.001, 3000);
    assert_eq!(end, StreamEnd::Completed { rows: 3001 });
    assert_diagram_parity(&hand_rows, &d.simulate_rk4(0.001, 3000).unwrap());
    assert_eq!(hand_rows, rows);
}

#[test]
fn visitor_stop_ends_before_the_next_step_and_reruns_from_clean_state() {
    let g = pid_motor_graph();
    let batch = g.simulate_rk4(0.001, 3000).unwrap();
    let stop_after = |g: &CompiledGraph| {
        let mut rows = Vec::new();
        let end = g
            .stream_rk4(0.001, 3000, |r| {
                rows.push(Row::from(r));
                if r.step == 37 {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap();
        (rows, end)
    };
    let (rows, end) = stop_after(&g);
    assert_eq!(rows.len(), 38);
    assert_eq!(end, StreamEnd::Stopped { step: 37, rows: 38 });
    let prefix = GraphTrace {
        times: batch.times[..38].to_vec(),
        channels: batch
            .channels
            .iter()
            .map(|c| gb::ChannelTrace {
                node: c.node,
                label: c.label.clone(),
                values: c.values[..38].to_vec(),
            })
            .collect(),
    };
    assert_graph_parity(&rows, &prefix);

    // No state survives a stopped run: a full run and a second stop match.
    let (full, end) = collect_graph(&g, 0.001, 3000);
    assert_eq!(end, StreamEnd::Completed { rows: 3001 });
    assert_graph_parity(&full, &batch);
    assert_eq!(
        stop_after(&g),
        (rows, StreamEnd::Stopped { step: 37, rows: 38 })
    );

    // Breaking on the final row reports a stop, not a completion.
    let mut calls = 0;
    let end = g
        .stream_rk4(0.001, 5, |_| {
            calls += 1;
            if calls == 6 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap();
    assert_eq!((calls, end), (6, StreamEnd::Stopped { step: 5, rows: 6 }));
}

#[test]
fn invalid_time_and_algebraic_loops_fail_before_any_callback() {
    let g = gb::compile_text(TWO_SCOPE, MAX_BLOCKS).unwrap();
    for (dt, steps) in [
        (0., 10),
        (-0.001, 10),
        (f64::NAN, 10),
        (f64::INFINITY, 10),
        (0.001, 0),
    ] {
        let mut calls = 0;
        let r = g.stream_rk4(dt, steps, |_| {
            calls += 1;
            ControlFlow::Continue(())
        });
        assert_eq!(r, Err(SimError::InvalidTimeStep), "dt={dt} steps={steps}");
        assert_eq!(calls, 0);
        assert_eq!(
            g.simulate_rk4(dt, steps).err(),
            Some(SimError::InvalidTimeStep)
        );
    }

    // y = 2 (r - y): a direct-feedthrough cycle the graph compiler would
    // refuse, built directly on a diagram.
    let mut d = BlockDiagram::new(MAX_BLOCKS);
    let r = d.add_block(BlockKind::Constant(1.)).unwrap();
    let sum = d.add_block(BlockKind::SumDiff { pos: r, neg: 2 }).unwrap();
    let gain = d.add_block(BlockKind::Gain { input: sum, k: 2. }).unwrap();
    d.add_block(BlockKind::Scope { input: gain }).unwrap();
    let mut calls = 0;
    let r = d.stream_rk4(0.001, 1_000_000, |_| {
        calls += 1;
        ControlFlow::Continue(())
    });
    assert_eq!(r, Err(SimError::AlgebraicLoop));
    assert_eq!(calls, 0);
    assert_eq!(
        d.simulate_rk4(0.001, 10).err(),
        Some(SimError::AlgebraicLoop)
    );

    // A dangling signal id is also rejected first.
    let mut d = BlockDiagram::new(MAX_BLOCKS);
    d.add_block(BlockKind::Scope { input: 9 }).unwrap();
    let r = d.stream_rk4(0.001, 10, |_| {
        calls += 1;
        ControlFlow::Continue(())
    });
    assert_eq!((r, calls), (Err(SimError::InvalidConnection), 0));
}

/// A constant-space sink: running sums and the last row only.
#[derive(Default)]
struct Sink {
    rows: usize,
    sum: [f64; 2],
    last: [f64; 2],
}

impl Sink {
    fn visit(&mut self, r: ScopeRow<'_>) -> ControlFlow<()> {
        self.rows += 1;
        for ((sum, last), &v) in self.sum.iter_mut().zip(&mut self.last).zip(r.values) {
            *sum += v;
            *last = v;
        }
        ControlFlow::Continue(())
    }
}

#[test]
fn streamed_run_peak_allocation_does_not_grow_with_steps() {
    let g = gb::compile_text(TWO_SCOPE, MAX_BLOCKS).unwrap();
    let run = |steps: usize| {
        peak_live(|| {
            let mut sink = Sink::default();
            let end = g.stream_rk4(0.001, steps, |r| sink.visit(r)).unwrap();
            (end, sink)
        })
    };
    let ((end_small, small), peak_small) = run(1_000);
    let ((end_large, large), peak_large) = run(100_000);
    let (batch, peak_batch) = peak_live(|| g.simulate_rk4(0.001, 1_000).unwrap());
    println!(
        "peak live bytes: stream 1000 steps={peak_small}, stream 100000 steps={peak_large}, \
         batch 1000 steps={peak_batch}"
    );
    assert_eq!(end_small, StreamEnd::Completed { rows: 1_001 });
    assert_eq!(end_large, StreamEnd::Completed { rows: 100_001 });
    assert_eq!((small.rows, large.rows), (1_001, 100_001));
    // The sink really saw the run: its last row is the batch's last row.
    assert_eq!(
        small.last[0].to_bits(),
        batch.channels[0].values[1000].to_bits()
    );
    assert_eq!(
        small.last[1].to_bits(),
        batch.channels[1].values[1000].to_bits()
    );
    assert!(large.sum[0] > small.sum[0]);

    // Solver storage is sized by the diagram only: 100x the steps, same peak.
    assert!(peak_small > 0, "the solver allocates its working storage");
    assert_eq!(peak_small, peak_large);
    // A step-sized trace would hold at least one f64 time per row.
    let one_column = 1_001 * std::mem::size_of::<f64>();
    assert!(peak_small < one_column, "{peak_small} >= {one_column}");
    // The batch API does retain the trace, which the stream avoids.
    assert!(peak_batch >= 3 * one_column, "{peak_batch}");
}

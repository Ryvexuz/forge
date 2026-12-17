//! Arbitrary `nodegraph::Graph` topologies compiled by `graph_bridge`.

use block_sim::graph_bridge::{self as gb, CompiledGraph, GraphTrace};
use block_sim::motor::MotorDiagram;
use block_sim::{BlockDiagram, BlockKind, SimError};
use nodegraph::graph::{Graph, NodeId, Position};
use nodegraph::kind::KindRegistry;
use nodegraph::value::Value::{self, F64, Int, Text};

const MAX_BLOCKS: usize = 512;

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

    fn add(&mut self, kind: &str, params: &[Value]) -> NodeId {
        let x = self.graph.node_count() as f32 * 120.;
        self.graph
            .add_node(&self.registry, kind, params.to_vec(), Position { x, y: 0. })
            .unwrap()
    }

    /// Add a node and wire `inputs` (port, source node) to it.
    fn block(&mut self, kind: &str, params: &[Value], inputs: &[(&str, NodeId)]) -> NodeId {
        let id = self.add(kind, params);
        for &(port, from) in inputs {
            self.graph.connect(from, "out", id, port).unwrap();
        }
        id
    }

    fn scope(&mut self, label: &str, from: NodeId) -> NodeId {
        self.block(gb::SCOPE, &[Text(label.into())], &[("in", from)])
    }

    fn goto(&mut self, tag: i64, from: NodeId) -> NodeId {
        self.block(gb::GOTO, &[Int(tag)], &[("in", from)])
    }

    fn from(&mut self, tag: i64) -> NodeId {
        self.add(gb::FROM, &[Int(tag)])
    }

    fn compile(&self) -> Result<CompiledGraph, SimError> {
        gb::compile(&self.graph, MAX_BLOCKS)
    }
}

// Mass-spring-damper m x'' + c x' + k x = F built only from SumDiff, Gain and
// two Integrators. Publishes velocity on tag 2 and position on tag 1, and
// returns (velocity, position) integrators.
const M: f64 = 2.0;
const C: f64 = 4.0;
const K: f64 = 2.0;

fn mass_spring_damper(b: &mut Builder, force: NodeId) -> (NodeId, NodeId) {
    let v_fb = b.from(2);
    let x_fb = b.from(1);
    let damping = b.block(gb::GAIN, &[F64(C)], &[("in", v_fb)]);
    let spring = b.block(gb::GAIN, &[F64(K)], &[("in", x_fb)]);
    let s1 = b.block(gb::SUM_DIFF, &[], &[("pos", force), ("neg", damping)]);
    let s2 = b.block(gb::SUM_DIFF, &[], &[("pos", s1), ("neg", spring)]);
    let accel = b.block(gb::GAIN, &[F64(1. / M)], &[("in", s2)]);
    let v = b.block(gb::INTEGRATOR, &[F64(0.)], &[("in", accel)]);
    let x = b.block(gb::INTEGRATOR, &[F64(0.)], &[("in", v)]);
    b.goto(2, v);
    b.goto(1, x);
    (v, x)
}

/// Cascade: outer P position loop -> velocity set-point, inner PI velocity
/// loop -> force, through a saturation, into the plant.
fn cascade(sat_limit: f64) -> Builder {
    let mut b = Builder::new();
    let r = b.block(gb::STEP, &[F64(0.), F64(0.), F64(1.)], &[]);
    let x_fb = b.from(1);
    let e_x = b.block(gb::SUM_DIFF, &[], &[("pos", r), ("neg", x_fb)]);
    let max = F64(1e6);
    let outer = b.block(
        gb::PID,
        &[F64(KPO), F64(0.), F64(0.), max.clone()],
        &[("error", e_x)],
    );
    let v_fb = b.from(2);
    let e_v = b.block(gb::SUM_DIFF, &[], &[("pos", outer), ("neg", v_fb)]);
    let inner = b.block(
        gb::PID,
        &[F64(KPI), F64(KII), F64(0.), max],
        &[("error", e_v)],
    );
    let force = b.block(
        gb::SATURATION,
        &[F64(-sat_limit), F64(sat_limit)],
        &[("in", inner)],
    );
    let (v, x) = mass_spring_damper(&mut b, force);
    b.scope("position_m", x);
    b.scope("velocity_m_s", v);
    b.scope("force_n", force);
    b
}

// With m=2, c=4, k=2, Kpo=1, Kpi=2, Kii=4 the loop is
// X/R = Kpo (Kpi s + Kii) / (m s^3 + (c+Kpi) s^2 + (k + Kpi Kpo + Kii) s + Kii Kpo)
//     = (s + 2) / (s^3 + 3 s^2 + 4 s + 2) = (s + 2) / ((s + 1)(s^2 + 2 s + 2)).
// Partial fractions of X(s) = (s+2) / (s (s+1)(s^2+2s+2)) give the unit step
// response below; v = x', and F = m x'' + c x' + k x.
const KPO: f64 = 1.0;
const KPI: f64 = 2.0;
const KII: f64 = 4.0;

fn x_exact(t: f64) -> f64 {
    1. - (-t).exp() * (1. + t.sin())
}
fn v_exact(t: f64) -> f64 {
    (-t).exp() * (1. - t.cos() + t.sin())
}
fn f_exact(t: f64) -> f64 {
    2. + 2. * (-t).exp() * t.sin()
}

const DT: f64 = 0.01;
const STEPS: usize = 1000;

fn max_error(trace: &GraphTrace, label: &str, exact: fn(f64) -> f64) -> f64 {
    let values = trace.channel(label).unwrap();
    trace
        .times
        .iter()
        .zip(values)
        .map(|(&t, &y)| (y - exact(t)).abs())
        .fold(0., f64::max)
}

#[test]
fn cascaded_pid_mass_spring_damper_matches_analytic_step_response() {
    let b = cascade(50.);
    let compiled = b.compile().unwrap();
    // 1 step + 2 sums + 2 PIDs + 1 saturation + 7 plant blocks + 3 scopes.
    assert_eq!(compiled.diagram().blocks.len(), 16);
    let labels: Vec<_> = compiled
        .channels()
        .iter()
        .map(|c| c.label.as_str())
        .collect();
    assert_eq!(labels, ["position_m", "velocity_m_s", "force_n"]);
    let trace = compiled.simulate_rk4(DT, STEPS).unwrap();
    assert_eq!(trace.times.len(), STEPS + 1);
    assert_eq!(trace.channels.len(), 3);
    // The PID derivative gains are zero and the step is already high at t=0,
    // so the closed loop is the smooth linear ODE above. Classic RK4 has
    // global error O(dt^4); with dt=0.01 and |lambda| <= sqrt(2) that is of
    // order 1e-9 (observed max ~2.5e-10), below the 1e-8 tolerance.
    let ex = max_error(&trace, "position_m", x_exact);
    let ev = max_error(&trace, "velocity_m_s", v_exact);
    let ef = max_error(&trace, "force_n", f_exact);
    println!("max |error| position={ex:e} velocity={ev:e} force={ef:e}");
    assert!(ex < 1e-8 && ev < 1e-8 && ef < 1e-8);
    let x = trace.channel("position_m").unwrap();
    for (i, expected) in [(0, 0.), (100, 0.32256), (300, 0.94319), (1000, 0.99998)] {
        assert!(
            (x[i] - expected).abs() < 1e-4,
            "x({}) = {}",
            trace.times[i],
            x[i]
        );
    }
    // The saturation at +-50 N never engages: peak force is 2 + 2 e^{-pi/4} sin(pi/4).
    let peak = trace
        .channel("force_n")
        .unwrap()
        .iter()
        .fold(0., |a: f64, &b| a.max(b));
    assert!((peak - (2. + 2f64.sqrt() * (-std::f64::consts::FRAC_PI_4).exp())).abs() < 1e-4);

    // The same diagram survives canonical .bsg text unchanged.
    let text = nodegraph::format::write(&b.graph).unwrap();
    let reopened = gb::compile_text(&text, MAX_BLOCKS).unwrap();
    assert_eq!(reopened.simulate_rk4(DT, STEPS).unwrap(), trace);
    let csv = trace.to_csv();
    let mut lines = csv.lines();
    assert_eq!(lines.next(), Some("t_s,position_m,velocity_m_s,force_n"));
    let row: Vec<f64> = lines
        .nth(300)
        .unwrap()
        .split(',')
        .map(|c| c.parse().unwrap())
        .collect();
    assert_eq!(
        row,
        [
            trace.times[300],
            x[300],
            trace.channels[1].values[300],
            trace.channels[2].values[300]
        ]
    );
    assert_eq!(csv.lines().count(), STEPS + 2);
}

#[test]
fn active_saturation_limits_force_and_slows_the_cascade() {
    // Unsaturated force starts at 2 N and peaks near 2.64 N; clip at 2.3 N.
    let trace = cascade(2.3)
        .compile()
        .unwrap()
        .simulate_rk4(DT, 3000)
        .unwrap();
    let force = trace.channel("force_n").unwrap();
    let peak = force.iter().fold(f64::MIN, |a, &b| a.max(b));
    assert_eq!(peak, 2.3);
    assert!(force.iter().filter(|&&f| f == 2.3).count() > 10);
    let x = trace.channel("position_m").unwrap();
    // Less force than the linear loop: position lags the analytic response.
    let lag = trace
        .times
        .iter()
        .zip(x)
        .map(|(&t, &y)| x_exact(t) - y)
        .fold(f64::MIN, f64::max);
    println!("saturated peak={peak} max lag={lag:e} x(30)={}", x[3000]);
    assert!(lag > 1e-2);
    // Steady force k*x = 2 N is inside the limit, so integral action still
    // removes the error.
    assert!((x[3000] - 1.).abs() < 1e-3);
}

#[test]
fn open_loop_mass_spring_damper_matches_critically_damped_solution() {
    // x'' + 2x' + x = F/m with F = 2: x = 1 - (1 + t) e^{-t}.
    let mut b = Builder::new();
    let f = b.block(gb::CONSTANT, &[F64(2.)], &[]);
    let (_, x) = mass_spring_damper(&mut b, f);
    b.scope("x", x);
    let trace = b.compile().unwrap().simulate_rk4(DT, STEPS).unwrap();
    let e = max_error(&trace, "x", |t| 1. - (1. + t) * (-t).exp());
    println!("open loop max |error|={e:e}");
    assert!(e < 1e-8);
}

#[test]
fn first_order_lag_matches_exponential() {
    let mut b = Builder::new();
    // The step is high from t=0, so the input is smooth over the whole run
    // (a mid-run step puts a discontinuity inside one RK4 interval).
    let u = b.block(gb::STEP, &[F64(0.), F64(0.), F64(3.)], &[]);
    let lag = b.block(gb::FIRST_ORDER_LAG, &[F64(0.25), F64(1.)], &[("in", u)]);
    b.scope("lag", lag);
    let trace = b.compile().unwrap().simulate_rk4(0.001, 2000).unwrap();
    let y = trace.channel("lag").unwrap();
    // tau y' = 3 - y, y(0) = 1: y = 3 - 2 e^{-t/tau}.
    for (i, &t) in trace.times.iter().enumerate() {
        let exact = 3. - 2. * (-t / 0.25).exp();
        assert!(
            (y[i] - exact).abs() < 1e-10,
            "t={t} y={} exact={exact}",
            y[i]
        );
    }
    // A lag is a state block, so it breaks a feedback loop: y' = (-y - y)/tau.
    let mut b = Builder::new();
    let fb = b.from(7);
    let neg = b.block(gb::GAIN, &[F64(-1.)], &[("in", fb)]);
    let lag = b.block(gb::FIRST_ORDER_LAG, &[F64(0.5), F64(1.)], &[("in", neg)]);
    b.goto(7, lag);
    b.scope("y", lag);
    let trace = b.compile().unwrap().simulate_rk4(0.001, 1000).unwrap();
    let end = *trace.channel("y").unwrap().last().unwrap();
    assert!((end - (-2f64 / 0.5).exp()).abs() < 1e-9, "{end}");
}

#[test]
fn graph_dc_motor_pid_equals_hand_built_block_diagram() {
    let motor = [
        F64(1.0),
        F64(0.01),
        F64(0.1),
        F64(0.1),
        F64(0.002),
        F64(0.004),
    ];
    let mut b = Builder::new();
    let sp = b.block(gb::STEP, &[F64(0.), F64(0.), F64(100.)], &[]);
    let w_fb = b.from(1);
    let err = b.block(gb::SUM_DIFF, &[], &[("pos", sp), ("neg", w_fb)]);
    let pid = b.block(
        gb::PID,
        &[F64(1.2), F64(1.8), F64(0.02), F64(48.)],
        &[("error", err)],
    );
    let m = b.block(gb::DC_MOTOR, &motor, &[("voltage", pid)]);
    b.goto(1, m);
    b.scope("omega", m);
    b.scope("volts", pid);
    let graph = b.compile().unwrap().simulate_rk4(0.001, 3000).unwrap();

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
    let hand = d.simulate_rk4(0.001, 3000).unwrap();
    assert_eq!(graph.times, hand.times);
    for (channel, samples) in graph.channels.iter().zip(&hand.scope_samples) {
        let values: Vec<_> = samples.iter().map(|s| s.1).collect();
        assert_eq!(channel.values, values, "{}", channel.label);
    }
    assert!((graph.channel("omega").unwrap()[3000] - 100.).abs() < 1.);
}

#[test]
fn direct_feedthrough_loops_are_algebraic_loops() {
    // r - 2y = y has no state in the loop.
    let mut b = Builder::new();
    let r = b.block(gb::STEP, &[F64(0.), F64(0.), F64(1.)], &[]);
    let fb = b.from(1);
    let sum = b.block(gb::SUM_DIFF, &[], &[("pos", r), ("neg", fb)]);
    let gain = b.block(gb::GAIN, &[F64(2.)], &[("in", sum)]);
    b.goto(1, gain);
    b.scope("y", gain);
    assert_eq!(b.compile().err(), Some(SimError::AlgebraicLoop));
    // The rejection also holds from text.
    let text = nodegraph::format::write(&b.graph).unwrap();
    assert_eq!(
        gb::compile_text(&text, MAX_BLOCKS).err(),
        Some(SimError::AlgebraicLoop)
    );

    // A PID's proportional path is direct feedthrough too.
    let mut b = Builder::new();
    let fb = b.from(4);
    let sat = b.block(gb::SATURATION, &[F64(-1.), F64(1.)], &[("in", fb)]);
    let pid = b.block(
        gb::PID,
        &[F64(1.), F64(1.), F64(0.), F64(10.)],
        &[("error", sat)],
    );
    b.goto(4, pid);
    assert_eq!(b.compile().err(), Some(SimError::AlgebraicLoop));

    // Wires that only feed each other carry no block at all.
    let mut b = Builder::new();
    let a = b.from(1);
    b.goto(2, a);
    let c = b.from(2);
    b.goto(1, c);
    let g = b.block(gb::GAIN, &[F64(1.)], &[("in", a)]);
    b.scope("g", g);
    assert_eq!(b.compile().err(), Some(SimError::AlgebraicLoop));
}

#[test]
fn malformed_graphs_get_typed_errors() {
    let mut b = Builder::new();
    let fb = b.from(9);
    b.scope("y", fb);
    assert_eq!(b.compile().err(), Some(SimError::UnresolvedFeedbackTag(9)));

    let mut b = Builder::new();
    let one = b.block(gb::CONSTANT, &[F64(1.)], &[]);
    b.goto(3, one);
    b.goto(3, one);
    assert_eq!(b.compile().err(), Some(SimError::DuplicateFeedbackTag(3)));

    let mut b = Builder::new();
    let one = b.block(gb::CONSTANT, &[F64(1.)], &[]);
    let sum = b.block(gb::SUM_DIFF, &[], &[("pos", one)]);
    assert_eq!(
        b.compile().err(),
        Some(SimError::UnconnectedInput {
            node: sum.0,
            port: "neg".into()
        })
    );

    let mut b = Builder::new();
    let one = b.block(gb::CONSTANT, &[F64(1.)], &[]);
    let sat = b.block(gb::SATURATION, &[F64(1.), F64(-1.)], &[("in", one)]);
    assert_eq!(
        b.compile().err(),
        Some(SimError::InvalidParameter {
            node: sat.0,
            name: "hi".into()
        })
    );

    let mut b = Builder::new();
    let one = b.block(gb::CONSTANT, &[F64(1.)], &[]);
    let lag = b.block(gb::FIRST_ORDER_LAG, &[F64(0.), F64(0.)], &[("in", one)]);
    assert_eq!(
        b.compile().err(),
        Some(SimError::InvalidParameter {
            node: lag.0,
            name: "tau".into()
        })
    );

    let mut b = Builder::new();
    let one = b.block(gb::CONSTANT, &[F64(1.)], &[]);
    b.scope("same", one);
    let dup = b.scope("same", one);
    assert_eq!(
        b.compile().err(),
        Some(SimError::InvalidParameter {
            node: dup.0,
            name: "label".into()
        })
    );

    // Non-block kinds are refused even when the document registry knows them.
    let mut registry = KindRegistry::new();
    nodegraph::kinds::math::register(&mut registry).unwrap();
    let mut graph = Graph::new();
    let id = graph
        .add_node(
            &registry,
            "math.constant",
            vec![F64(1.)],
            Position { x: 0., y: 0. },
        )
        .unwrap();
    assert_eq!(
        gb::compile(&graph, MAX_BLOCKS).err(),
        Some(SimError::UnknownNodeKind {
            node: id.0,
            type_name: "math.constant".into()
        })
    );
    assert!(matches!(
        gb::compile_text(&nodegraph::format::write(&graph).unwrap(), MAX_BLOCKS),
        Err(SimError::InvalidGraph(_))
    ));
    assert!(matches!(
        gb::open_document(&"x".repeat(gb::MAX_GRAPH_BYTES + 1)),
        Err(SimError::InvalidGraph(_))
    ));

    // Static demand evaluation is refused rather than invented.
    let mut doc =
        gb::open_document(&nodegraph::format::write(&cascade(50.).graph).unwrap()).unwrap();
    assert!(doc.evaluate(NodeId(0), "out").is_err());
}

#[test]
fn max_blocks_limit_counts_simulated_blocks_only() {
    let b = cascade(50.);
    // 16 simulated blocks plus 6 wire nodes.
    assert_eq!(b.graph.node_count(), 22);
    assert_eq!(
        gb::compile(&b.graph, 15).err(),
        Some(SimError::BlockLimitExceeded)
    );
    assert!(gb::compile(&b.graph, 16).is_ok());
}

#[test]
fn handwritten_bsg_text_compiles_with_two_scope_channels() {
    let text = "schema=1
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
    let trace = gb::compile_text(text, MAX_BLOCKS)
        .unwrap()
        .simulate_rk4(0.001, 1000)
        .unwrap();
    let t = 1.0_f64;
    let lag = 4. * (1. - (-t / 0.5).exp());
    // Integral of the lag output: 4 (t - tau (1 - e^{-t/tau})).
    let area = 4. * (t - 0.5 * (1. - (-t / 0.5).exp()));
    assert!((trace.channel("lag").unwrap()[1000] - lag).abs() < 1e-9);
    assert!((trace.channel("area").unwrap()[1000] - area).abs() < 1e-9);
    assert!(trace.to_csv().starts_with("t_s,lag,area\n0,0,0\n"));
}

#[test]
fn legacy_six_node_motor_still_opens_and_runs() {
    let motor = MotorDiagram::new().unwrap();
    let text = motor.write().unwrap();
    let reopened = MotorDiagram::open(&text).unwrap();
    assert_eq!(reopened.write().unwrap(), text);
    let trace = reopened.run().unwrap();
    assert_eq!(trace.samples.len(), 4001);
    assert!(trace.steady_error < 0.005);
    // The legacy file is not a block.* graph; the bridge refuses it with a
    // typed error instead of guessing.
    assert!(matches!(
        gb::compile_text(&text, MAX_BLOCKS),
        Err(SimError::InvalidGraph(_))
    ));
}

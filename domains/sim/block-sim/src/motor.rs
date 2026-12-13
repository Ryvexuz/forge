//! Sampled motor v1, a separate digital controller from the continuous
//! BlockDiagram PID. One graph demand evaluates a sample, never an RK stage.
//! The only feedback is the state boundary. Read speed, current, previous
//! error and integral at k, then latch all four values for k+1 together.
//! The motor starts at rest with zero controller history. Speed is in rad/s,
//! current in A, voltage in V and time in seconds.

use nodegraph::{
    document::GraphDocument,
    eval::Evaluator,
    graph::{Graph, NodeId},
    kind::{KindRegistry, NodeError, NodeKind, ParamDesc, PortDesc},
    subgraph::{AssetSource, SubgraphError},
    value::{Value, Value::F64, ValueType},
};

pub const PERIOD_S: f64 = 0.001;
pub const STEPS: usize = 4000;
pub const MAX_BYTES: usize = 8192;
const LIMIT_V: f64 = 48.0;

const INITIAL: &str = "schema=1
kind=graph
nodes
0,math.constant,0,0,value=100
1,motor.state.v1,0,100,speed=0;current=0;previous=0;integral=0
2,math.subtract,140,0,
3,motor.pid.v1,280,0,kp=1.2;ki=1.8;kd=0.02
4,motor.drive.v1,420,0,
5,motor.scope.v1,280,100,
edges
0.out,2.a
1.current,4.current
1.integral,3.integral
1.previous,3.previous
1.speed,2.b
1.speed,4.speed
1.speed,5.signal
2.out,3.error
3.voltage,4.voltage
";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    pub target_rad_s: f64,
    /// Volts per rad/s.
    pub kp: f64,
    /// Volts per radian of integrated error.
    pub ki: f64,
    /// Volts per rad/s².
    pub kd: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Speed,
    Error,
    Voltage,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub t_s: f64,
    pub speed_rad_s: f64,
    pub current_a: f64,
    pub error_rad_s: f64,
    pub voltage_v: f64,
    /// Measured at the selected node output at t_s, before advancing state.
    pub scope: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Trace {
    pub samples: Vec<Sample>,
    /// Peak positive excess divided by the step amplitude.
    pub overshoot: f64,
    /// Worst absolute relative speed error over the final 0.5 seconds.
    pub steady_error: f64,
    /// First sample after the last excursion beyond 2% of the target.
    pub settled_s: f64,
}

// Neither a path nor a registry supplied by the file may introduce other assets.
struct NoAssets;
impl AssetSource for NoAssets {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        Err(SubgraphError::MissingAsset { path: path.into() })
    }
}

struct Kind {
    name: &'static str,
    ins: Vec<PortDesc>,
    outs: Vec<PortDesc>,
    params: Vec<ParamDesc>,
}

fn register(r: &mut KindRegistry) -> Result<(), NodeError> {
    nodegraph::kinds::math::register(r)?;
    let ports = |names: &[&str]| {
        names
            .iter()
            .map(|n| PortDesc {
                name: (*n).into(),
                value_type: ValueType::F64,
            })
            .collect()
    };
    let state = ["speed", "current", "previous", "integral"];
    let mut add = |name, inputs: &[&str], outputs: &[&str], parameters: &[&str]| {
        r.add(Box::new(Kind {
            name,
            ins: ports(inputs),
            outs: ports(outputs),
            params: parameters
                .iter()
                .map(|p| ParamDesc {
                    name: (*p).into(),
                    value_type: ValueType::F64,
                })
                .collect(),
        }))
    };
    add("motor.state.v1", &[], &state, &state)?;
    add(
        "motor.pid.v1",
        &["error", "previous", "integral"],
        &["voltage", "next_integral"],
        &["kp", "ki", "kd"],
    )?;
    add(
        "motor.drive.v1",
        &["voltage", "speed", "current"],
        &["next_speed", "next_current"],
        &[],
    )?;
    add("motor.scope.v1", &["signal"], &["sample"], &[])
}

impl NodeKind for Kind {
    fn type_name(&self) -> &str {
        self.name
    }
    fn inputs(&self) -> &[PortDesc] {
        &self.ins
    }
    fn outputs(&self) -> &[PortDesc] {
        &self.outs
    }
    fn params(&self) -> &[ParamDesc] {
        &self.params
    }
    fn eval(&self, p: &[Value], inputs: &[Value]) -> Result<Vec<Value>, NodeError> {
        let outputs = match (self.name, p, inputs) {
            ("motor.state.v1", [F64(_), F64(_), F64(_), F64(_)], []) => p.to_vec(),
            ("motor.scope.v1", [], [F64(signal)]) => vec![F64(*signal)],
            (
                "motor.pid.v1",
                [F64(kp), F64(ki), F64(kd)],
                [F64(e), F64(previous), F64(integral)],
            ) => {
                let demand = kp * e + ki * integral + kd * (e - previous) / PERIOD_S;
                let hold = demand.abs() >= LIMIT_V && demand * e > 0.;
                let next = if hold {
                    *integral
                } else {
                    integral + PERIOD_S * e
                };
                vec![F64(demand.clamp(-LIMIT_V, LIMIT_V)), F64(next)]
            }
            ("motor.drive.v1", [], [F64(v), F64(w), F64(i)]) => {
                // Ideal armature. R=1 ohm, L=0.01 H, kt=0.1 N m/A,
                // ke=0.1 V s/rad, J=0.002 kg m², b=0.004 N m s/rad.
                // Hold this sample's voltage for four equal RK4 substeps.
                let states = numerics::ode::rk4(
                    |_, s| {
                        vec![
                            (0.1 * s[1] - 0.004 * s[0]) / 0.002,
                            (v - s[1] - 0.1 * s[0]) / 0.01,
                        ]
                    },
                    0.,
                    PERIOD_S,
                    &[*w, *i],
                    4,
                )
                .map_err(|e| NodeError::Evaluation(format!("motor integration: {e:?}")))?;
                vec![F64(states.y[4][0]), F64(states.y[4][1])]
            }
            _ => return Err(NodeError::Evaluation("invalid motor inputs".into())),
        };
        if outputs.iter().all(|v| matches!(v,F64(x) if x.is_finite())) {
            Ok(outputs)
        } else {
            Err(NodeError::Evaluation("nonfinite motor sample".into()))
        }
    }
}

#[derive(Clone, Debug)]
pub struct MotorDiagram {
    graph: Graph,
    tuning: Tuning,
    scope: Scope,
    target: NodeId,
    state: NodeId,
    error: NodeId,
    pid: NodeId,
    drive: NodeId,
    probe: NodeId,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl MotorDiagram {
    pub fn new() -> Result<Self, String> {
        Self::open(INITIAL)
    }

    pub fn open(text: &str) -> Result<Self, String> {
        if text.len() > MAX_BYTES || text.lines().count() > 24 {
            return Err("motor diagram exceeds limits".into());
        }
        let doc = GraphDocument::open(text, &NoAssets, &register).map_err(err)?;
        let g = doc.graph();
        if g.node_count() != 6 || !g.exports().is_empty() {
            return Err("expected a six-node motor graph".into());
        }
        let id = |kind: &str| {
            g.nodes()
                .find(|(_, n)| n.type_name == kind)
                .map(|(i, _)| i)
                .ok_or_else(|| format!("missing {kind}"))
        };
        let target = id("math.constant")?;
        let state = id("motor.state.v1")?;
        let error = id("math.subtract")?;
        let pid = id("motor.pid.v1")?;
        let drive = id("motor.drive.v1")?;
        let probe = id("motor.scope.v1")?;
        let source = |i, port: &str| g.source_of(i, port).map(|e| (e.from, e.from_port.as_str()));
        for (i, input, from, output) in [
            (error, "a", target, "out"),
            (error, "b", state, "speed"),
            (pid, "error", error, "out"),
            (pid, "previous", state, "previous"),
            (pid, "integral", state, "integral"),
            (drive, "voltage", pid, "voltage"),
            (drive, "speed", state, "speed"),
            (drive, "current", state, "current"),
        ] {
            if source(i, input) != Some((from, output)) {
                return Err(format!("invalid motor link to {}.{input}", i.0));
            }
        }
        let scope = match source(probe, "signal") {
            Some((n, "speed")) if n == state => Scope::Speed,
            Some((n, "out")) if n == error => Scope::Error,
            Some((n, "voltage")) if n == pid => Scope::Voltage,
            _ => return Err("scope must read speed, error or voltage".into()),
        };
        let param = |i, j: usize| match g.node(i).unwrap().params[j].1 {
            F64(v) => v,
            _ => unreachable!(),
        };
        if (0..4).any(|j| param(state, j) != 0.) {
            return Err("initial state must be zero".into());
        }
        let tuning = Tuning {
            target_rad_s: param(target, 0),
            kp: param(pid, 0),
            ki: param(pid, 1),
            kd: param(pid, 2),
        };
        if !(10.0..=200.0).contains(&tuning.target_rad_s)
            || !(0.0..=5.0).contains(&tuning.kp)
            || !(0.0..=10.0).contains(&tuning.ki)
            || !(0.0..=0.1).contains(&tuning.kd)
        {
            return Err("unsupported target or PID gains".into());
        }
        Ok(Self {
            graph: g.clone(),
            tuning,
            scope,
            target,
            state,
            error,
            pid,
            drive,
            probe,
        })
    }

    pub fn write(&self) -> Result<String, String> {
        nodegraph::format::write(&self.graph).map_err(err)
    }
    pub fn tuning(&self) -> Tuning {
        self.tuning
    }
    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn tune(&mut self, t: Tuning) -> Result<(), String> {
        let mut candidate =
            GraphDocument::open(&self.write()?, &NoAssets, &register).map_err(err)?;
        candidate
            .edit(|e| {
                e.set_param(self.target, "value", F64(t.target_rad_s))?;
                e.set_param(self.pid, "kp", F64(t.kp))?;
                e.set_param(self.pid, "ki", F64(t.ki))?;
                e.set_param(self.pid, "kd", F64(t.kd))
            })
            .map_err(err)?;
        *self = Self::open(&candidate.write().map_err(err)?)?;
        Ok(())
    }

    pub fn connect(&mut self, scope: Scope) -> Result<(), String> {
        let mut candidate =
            GraphDocument::open(&self.write()?, &NoAssets, &register).map_err(err)?;
        let (from, port) = match scope {
            Scope::Speed => (self.state, "speed"),
            Scope::Error => (self.error, "out"),
            Scope::Voltage => (self.pid, "voltage"),
        };
        candidate
            .edit(|e| {
                e.disconnect(self.probe, "signal")?;
                e.connect(from, port, self.probe, "signal")
            })
            .map_err(err)?;
        *self = Self::open(&candidate.write().map_err(err)?)?;
        Ok(())
    }

    pub fn run(&self) -> Result<Trace, String> {
        let mut registry = KindRegistry::default();
        register(&mut registry).map_err(err)?;
        let mut g = self.graph.clone();
        let mut eval = Evaluator::new();
        let mut samples = Vec::with_capacity(STEPS + 1);
        for k in 0..=STEPS {
            let mut sample =
                |id, port: &str| match eval.evaluate(&g, &registry, (id, port)).map_err(err)? {
                    F64(v) if v.is_finite() => Ok(v),
                    _ => Err(format!("invalid {port} at sample {k}")),
                };
            let e = sample(self.error, "out")?;
            samples.push(Sample {
                t_s: k as f64 * PERIOD_S,
                speed_rad_s: sample(self.state, "speed")?,
                current_a: sample(self.state, "current")?,
                error_rad_s: e,
                voltage_v: sample(self.pid, "voltage")?,
                scope: sample(self.probe, "sample")?,
            });
            if k == STEPS {
                break;
            }
            let next = [
                ("speed", sample(self.drive, "next_speed")?),
                ("current", sample(self.drive, "next_current")?),
                ("previous", e),
                ("integral", sample(self.pid, "next_integral")?),
            ];
            for (name, v) in next {
                g.set_param(self.state, name, F64(v)).map_err(err)?;
            }
        }
        let target = self.tuning.target_rad_s;
        let tail = &samples[STEPS - 500..];
        let overshoot = samples
            .iter()
            .map(|s| -s.error_rad_s / target)
            .fold(0., f64::max);
        let steady_error = tail
            .iter()
            .map(|s| s.error_rad_s.abs() / target)
            .fold(0., f64::max);
        let settled_s = samples
            .iter()
            .rposition(|s| s.error_rad_s.abs() > 0.02 * target)
            .map_or(0., |i| (i + 1) as f64 * PERIOD_S);
        if tail
            .windows(2)
            .any(|w| (w[0].voltage_v - w[1].voltage_v).abs() > 1.0)
        {
            return Err("drive chatter above 1 V per final tick".into());
        }
        if overshoot > 0.10 || steady_error > 0.005 || settled_s > 3.5 {
            let settling = if settled_s > STEPS as f64 * PERIOD_S {
                "not settled by 4 s".to_string()
            } else {
                format!("settled in {settled_s:.3} s")
            };
            return Err(format!(
                "tracking failed: peak +{:.2}% tail {:.2}% {settling}",
                overshoot * 100.,
                steady_error * 100.
            ));
        }
        Ok(Trace {
            samples,
            overshoot,
            steady_error,
            settled_s,
        })
    }
}

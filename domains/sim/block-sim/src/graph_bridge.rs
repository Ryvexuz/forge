//! Compile a validated `nodegraph::Graph` of `block.*` nodes into a
//! [`BlockDiagram`] and integrate it with the diagram's RK4 solver.
//!
//! This is a parallel path to the legacy six-node sampled motor in
//! [`crate::motor`]; that file format and its behaviour are untouched.
//!
//! nodegraph graphs are acyclic by construction, so feedback is drawn with
//! tagged wire pairs, as in Simulink's Goto/From: a `block.goto` node with
//! `tag=N` publishes the signal on its `in` port, and every `block.from` node
//! with `tag=N` reads it. The bridge resolves the pairs into direct signal
//! links, so the compiled [`BlockDiagram`] can contain cycles. A cycle is
//! accepted only when a state block (integrator, first-order lag, DC motor)
//! breaks it; a direct-feedthrough cycle is rejected with
//! [`SimError::AlgebraicLoop`].
//!
//! Every simulation kind has F64 ports. Single-output kinds name their output
//! `out`. Ports and parameters, in order:
//!
//! | kind | inputs | parameters |
//! |---|---|---|
//! | `block.constant` | | `value` |
//! | `block.step` | | `t_step`, `low`, `high` |
//! | `block.gain` | `in` | `k` |
//! | `block.sum_diff` | `pos`, `neg` | |
//! | `block.saturation` | `in` | `lo`, `hi` |
//! | `block.integrator` | `in` | `init` |
//! | `block.first_order_lag` | `in` | `tau`, `init` |
//! | `block.pid` | `error` | `kp`, `ki`, `kd`, `max_out` |
//! | `block.dc_motor` | `voltage` | `r`, `l`, `kt`, `ke`, `j`, `b` |
//! | `block.scope` | `in` | `label` (Text), no outputs |
//! | `block.goto` | `in` | `tag` (Int), no outputs |
//! | `block.from` | | `tag` (Int) |

use std::collections::BTreeMap;
use std::ops::ControlFlow;

use nodegraph::{
    document::GraphDocument,
    graph::{Graph, Node, NodeId},
    kind::{KindRegistry, NodeError, NodeKind, ParamDesc, PortDesc},
    subgraph::{AssetSource, SubgraphError},
    value::{Value, ValueType},
};

use crate::sim::{BlockDiagram, BlockKind, ScopeRow, SimError, StreamEnd};

pub const CONSTANT: &str = "block.constant";
pub const STEP: &str = "block.step";
pub const GAIN: &str = "block.gain";
pub const SUM_DIFF: &str = "block.sum_diff";
pub const SATURATION: &str = "block.saturation";
pub const INTEGRATOR: &str = "block.integrator";
pub const FIRST_ORDER_LAG: &str = "block.first_order_lag";
pub const PID: &str = "block.pid";
pub const DC_MOTOR: &str = "block.dc_motor";
pub const SCOPE: &str = "block.scope";
pub const GOTO: &str = "block.goto";
pub const FROM: &str = "block.from";

/// Largest graph text accepted by [`open_document`] and [`compile_text`].
pub const MAX_GRAPH_BYTES: usize = 64 * 1024;

/// `(kind, inputs, outputs, parameters)`; parameters are F64 unless listed in
/// [`param_type`].
type KindSpec = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
);

const KINDS: [KindSpec; 12] = [
    (CONSTANT, &[], &["out"], &["value"]),
    (STEP, &[], &["out"], &["t_step", "low", "high"]),
    (GAIN, &["in"], &["out"], &["k"]),
    (SUM_DIFF, &["pos", "neg"], &["out"], &[]),
    (SATURATION, &["in"], &["out"], &["lo", "hi"]),
    (INTEGRATOR, &["in"], &["out"], &["init"]),
    (FIRST_ORDER_LAG, &["in"], &["out"], &["tau", "init"]),
    (PID, &["error"], &["out"], &["kp", "ki", "kd", "max_out"]),
    (
        DC_MOTOR,
        &["voltage"],
        &["out"],
        &["r", "l", "kt", "ke", "j", "b"],
    ),
    (SCOPE, &["in"], &[], &["label"]),
    (GOTO, &["in"], &[], &["tag"]),
    (FROM, &[], &["out"], &["tag"]),
];

fn param_type(kind: &str, name: &str) -> ValueType {
    match (kind, name) {
        (SCOPE, "label") => ValueType::Text,
        (GOTO | FROM, "tag") => ValueType::Int,
        _ => ValueType::F64,
    }
}

struct BlockNodeKind {
    name: &'static str,
    ins: Vec<PortDesc>,
    outs: Vec<PortDesc>,
    params: Vec<ParamDesc>,
}

impl NodeKind for BlockNodeKind {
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
    /// Block kinds describe continuous-time dynamics; their values exist only
    /// inside an RK4 run, so a static demand evaluation is refused.
    fn eval(&self, _: &[Value], _: &[Value]) -> Result<Vec<Value>, NodeError> {
        Err(NodeError::Evaluation(format!(
            "{} is simulated by block_sim::graph_bridge, not demand-evaluated",
            self.name
        )))
    }
}

/// Register every `block.*` kind. Pass this as the base kinds when opening a
/// graph document, or use [`open_document`].
pub fn register_kinds(registry: &mut KindRegistry) -> Result<(), NodeError> {
    let ports = |names: &[&str]| {
        names
            .iter()
            .map(|n| PortDesc {
                name: (*n).into(),
                value_type: ValueType::F64,
            })
            .collect()
    };
    for (name, ins, outs, params) in KINDS {
        registry.add(Box::new(BlockNodeKind {
            name,
            ins: ports(ins),
            outs: ports(outs),
            params: params
                .iter()
                .map(|p| ParamDesc {
                    name: (*p).into(),
                    value_type: param_type(name, p),
                })
                .collect(),
        }))?;
    }
    Ok(())
}

// Graph text may not pull in any other asset.
struct NoAssets;
impl AssetSource for NoAssets {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        Err(SubgraphError::MissingAsset { path: path.into() })
    }
}

/// Open canonical schema 1 graph text containing only `block.*` kinds.
pub fn open_document(text: &str) -> Result<GraphDocument, SimError> {
    if text.len() > MAX_GRAPH_BYTES {
        return Err(SimError::InvalidGraph(format!(
            "graph text exceeds {MAX_GRAPH_BYTES} bytes"
        )));
    }
    GraphDocument::open(text, &NoAssets, &register_kinds)
        .map_err(|e| SimError::InvalidGraph(e.to_string()))
}

/// Open and compile graph text in one step.
pub fn compile_text(text: &str, max_blocks: usize) -> Result<CompiledGraph, SimError> {
    compile(open_document(text)?.graph(), max_blocks)
}

/// One scope node and the diagram block that samples it.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeChannel {
    pub node: NodeId,
    pub block: usize,
    /// The scope's `label` parameter, or `scope<node id>` when it is empty.
    pub label: String,
}

/// A compiled diagram with the graph-node to block-index map.
pub struct CompiledGraph {
    diagram: BlockDiagram,
    blocks: BTreeMap<NodeId, usize>,
    channels: Vec<ScopeChannel>,
}

/// Labelled samples of every scope, in [`CompiledGraph::channels`] order.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphTrace {
    pub times: Vec<f64>,
    pub channels: Vec<ChannelTrace>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChannelTrace {
    pub node: NodeId,
    pub label: String,
    pub values: Vec<f64>,
}

impl CompiledGraph {
    pub fn diagram(&self) -> &BlockDiagram {
        &self.diagram
    }

    /// Block index for a simulated graph node. Wire nodes have none.
    pub fn block_of(&self, node: NodeId) -> Option<usize> {
        self.blocks.get(&node).copied()
    }

    /// Scope channels in ascending node id order.
    pub fn channels(&self) -> &[ScopeChannel] {
        &self.channels
    }

    pub fn simulate_rk4(&self, dt: f64, steps: usize) -> Result<GraphTrace, SimError> {
        let mut times = Vec::new();
        let mut values: Vec<Vec<f64>> = Vec::new();
        self.stream_rk4(dt, steps, |row| {
            if row.step == 0 {
                times.reserve_exact(steps + 1);
                values = vec![Vec::with_capacity(steps + 1); row.values.len()];
            }
            times.push(row.t);
            for (column, &v) in values.iter_mut().zip(row.values) {
                column.push(v);
            }
            ControlFlow::Continue(())
        })?;
        let channels = self
            .channels
            .iter()
            .zip(values)
            .map(|(c, values)| ChannelTrace {
                node: c.node,
                label: c.label.clone(),
                values,
            })
            .collect();
        Ok(GraphTrace { times, channels })
    }

    /// Stream scope rows as [`BlockDiagram::stream_rk4`] does, with one value
    /// per channel in [`Self::channels`] order. No trace is retained; the
    /// rows equal [`Self::simulate_rk4`] bitwise.
    pub fn stream_rk4<F>(&self, dt: f64, steps: usize, visit: F) -> Result<StreamEnd, SimError>
    where
        F: FnMut(ScopeRow<'_>) -> ControlFlow<()>,
    {
        // Channels are listed in node id order and blocks are numbered in node
        // id order, so channel order is the diagram's scope block order.
        debug_assert!(self.channels.windows(2).all(|w| w[0].block < w[1].block));
        self.diagram.stream_rk4(dt, steps, visit)
    }
}

impl GraphTrace {
    pub fn channel(&self, label: &str) -> Option<&[f64]> {
        self.channels
            .iter()
            .find(|c| c.label == label)
            .map(|c| c.values.as_slice())
    }

    /// CSV with header `t_s,<label>...` and one row per sample.
    pub fn to_csv(&self) -> String {
        let columns: Vec<_> = self
            .channels
            .iter()
            .map(|c| (c.label.as_str(), c.values.as_slice()))
            .collect();
        csv(&self.times, &columns)
    }
}

fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.into()
    }
}

/// Write `t_s,<name>...` CSV (RFC 4180 quoting for names). Values use Rust's
/// shortest round-trip formatting, so parsing a cell returns the exact `f64`.
/// Rows stop at the shortest column.
pub fn csv(times: &[f64], channels: &[(&str, &[f64])]) -> String {
    let rows = channels
        .iter()
        .map(|(_, v)| v.len())
        .fold(times.len(), usize::min);
    let mut out = String::from("t_s");
    for (name, _) in channels {
        out.push(',');
        out.push_str(&csv_field(name));
    }
    out.push('\n');
    for (row, t) in times.iter().enumerate().take(rows) {
        out.push_str(&t.to_string());
        for (_, values) in channels {
            out.push(',');
            out.push_str(&values[row].to_string());
        }
        out.push('\n');
    }
    out
}

fn f64_param(id: NodeId, node: &Node, name: &str) -> Result<f64, SimError> {
    match node.params.iter().find(|(n, _)| n == name) {
        Some((_, Value::F64(v))) if v.is_finite() => Ok(*v),
        _ => Err(SimError::InvalidParameter {
            node: id.0,
            name: name.into(),
        }),
    }
}

fn tag_param(id: NodeId, node: &Node) -> Result<i64, SimError> {
    match node.params.iter().find(|(n, _)| n == "tag") {
        Some((_, Value::Int(v))) => Ok(*v),
        _ => Err(SimError::InvalidParameter {
            node: id.0,
            name: "tag".into(),
        }),
    }
}

fn require(id: NodeId, name: &str, ok: bool) -> Result<(), SimError> {
    if ok {
        Ok(())
    } else {
        Err(SimError::InvalidParameter {
            node: id.0,
            name: name.into(),
        })
    }
}

/// Compile every `block.*` node of `graph` into a [`BlockDiagram`] limited to
/// `max_blocks` simulated blocks (`block.goto`/`block.from` wires do not count).
///
/// Fails with a typed [`SimError`] on an unknown kind, an unconnected input,
/// an invalid parameter, an unresolved or duplicated feedback tag, a subgraph
/// interface, too many blocks, or a direct-feedthrough loop
/// ([`SimError::AlgebraicLoop`]).
pub fn compile(graph: &Graph, max_blocks: usize) -> Result<CompiledGraph, SimError> {
    if !graph.exports().is_empty() {
        return Err(SimError::InvalidGraph(
            "subgraph exports cannot be simulated".into(),
        ));
    }
    let mut gotos = BTreeMap::new();
    let mut blocks = BTreeMap::new();
    for (id, node) in graph.nodes() {
        let kind = node.type_name.as_str();
        if !KINDS.iter().any(|(name, ..)| *name == kind) {
            return Err(SimError::UnknownNodeKind {
                node: id.0,
                type_name: node.type_name.clone(),
            });
        }
        // A graph built with another registry could carry different ports.
        let (_, ins, outs, _) = KINDS.iter().find(|(name, ..)| *name == kind).unwrap();
        let same = |ports: &[PortDesc], names: &[&str]| {
            ports.len() == names.len()
                && ports
                    .iter()
                    .zip(names)
                    .all(|(p, n)| p.name == *n && p.value_type == ValueType::F64)
        };
        if !same(&node.inputs, ins) || !same(&node.outputs, outs) {
            return Err(SimError::InvalidGraph(format!(
                "node {} does not have the {kind} ports",
                id.0
            )));
        }
        match kind {
            GOTO => {
                let tag = tag_param(id, node)?;
                if gotos.insert(tag, id).is_some() {
                    return Err(SimError::DuplicateFeedbackTag(tag));
                }
            }
            FROM => {}
            _ => {
                let index = blocks.len();
                blocks.insert(id, index);
            }
        }
    }
    if blocks.len() > max_blocks {
        return Err(SimError::BlockLimitExceeded);
    }
    for (id, node) in graph.nodes() {
        if node.type_name == FROM {
            let tag = tag_param(id, node)?;
            if !gotos.contains_key(&tag) {
                return Err(SimError::UnresolvedFeedbackTag(tag));
            }
        }
    }

    // Follow wire pairs back to the simulated block that drives an input.
    let source = |id: NodeId, port: &str| -> Result<usize, SimError> {
        let unconnected = |id: NodeId, port: &str| SimError::UnconnectedInput {
            node: id.0,
            port: port.into(),
        };
        let mut edge = graph
            .source_of(id, port)
            .ok_or_else(|| unconnected(id, port))?;
        // Each hop crosses a distinct goto unless the wires form a loop with
        // no block in it, which is a direct-feedthrough loop.
        for _ in 0..=gotos.len() {
            let from = edge.from;
            if let Some(&block) = blocks.get(&from) {
                return Ok(block);
            }
            let node = graph.node(from).expect("edge source exists");
            if node.type_name != FROM {
                return Err(SimError::InvalidGraph(format!(
                    "node {} has no output signal",
                    from.0
                )));
            }
            let tag = tag_param(from, node)?;
            let goto = *gotos
                .get(&tag)
                .ok_or(SimError::UnresolvedFeedbackTag(tag))?;
            edge = graph
                .source_of(goto, "in")
                .ok_or_else(|| unconnected(goto, "in"))?;
        }
        Err(SimError::AlgebraicLoop)
    };

    let mut diagram = BlockDiagram::new(max_blocks);
    let mut channels = Vec::new();
    // Gotos must be wired even if no from reads them.
    for &goto in gotos.values() {
        source(goto, "in")?;
    }
    for (&id, &index) in &blocks {
        let node = graph.node(id).expect("listed node");
        let p = |name: &str| f64_param(id, node, name);
        let block = match node.type_name.as_str() {
            CONSTANT => BlockKind::Constant(p("value")?),
            STEP => BlockKind::Step {
                t_step: p("t_step")?,
                low: p("low")?,
                high: p("high")?,
            },
            GAIN => BlockKind::Gain {
                input: source(id, "in")?,
                k: p("k")?,
            },
            SUM_DIFF => BlockKind::SumDiff {
                pos: source(id, "pos")?,
                neg: source(id, "neg")?,
            },
            SATURATION => {
                let (lo, hi) = (p("lo")?, p("hi")?);
                // f64::clamp panics when lo > hi.
                require(id, "hi", lo <= hi)?;
                BlockKind::Saturation {
                    input: source(id, "in")?,
                    lo,
                    hi,
                }
            }
            INTEGRATOR => BlockKind::Integrator {
                input: source(id, "in")?,
                init: p("init")?,
            },
            FIRST_ORDER_LAG => {
                let tau = p("tau")?;
                require(id, "tau", tau > 0.)?;
                BlockKind::FirstOrderLag {
                    input: source(id, "in")?,
                    tau,
                    init: p("init")?,
                }
            }
            PID => {
                let max_out = p("max_out")?;
                // The PID clamps to [-max_out, max_out].
                require(id, "max_out", max_out >= 0.)?;
                BlockKind::Pid {
                    err_in: source(id, "error")?,
                    kp: p("kp")?,
                    ki: p("ki")?,
                    kd: p("kd")?,
                    max_out,
                }
            }
            DC_MOTOR => {
                let (l, j) = (p("l")?, p("j")?);
                require(id, "l", l > 0.)?;
                require(id, "j", j > 0.)?;
                BlockKind::DcMotor {
                    voltage_in: source(id, "voltage")?,
                    r: p("r")?,
                    l,
                    kt: p("kt")?,
                    ke: p("ke")?,
                    j,
                    b: p("b")?,
                }
            }
            SCOPE => {
                let label = match node.params.iter().find(|(n, _)| n == "label") {
                    Some((_, Value::Text(t))) if !t.is_empty() => t.clone(),
                    Some((_, Value::Text(_))) => format!("scope{}", id.0),
                    _ => {
                        return Err(SimError::InvalidParameter {
                            node: id.0,
                            name: "label".into(),
                        });
                    }
                };
                if channels.iter().any(|c: &ScopeChannel| c.label == label) {
                    return Err(SimError::InvalidParameter {
                        node: id.0,
                        name: "label".into(),
                    });
                }
                channels.push(ScopeChannel {
                    node: id,
                    block: index,
                    label,
                });
                BlockKind::Scope {
                    input: source(id, "in")?,
                }
            }
            other => unreachable!("{other} is a wire kind"),
        };
        let added = diagram.add_block(block)?;
        debug_assert_eq!(added, index);
    }
    diagram.check_algebraic_loops()?;
    Ok(CompiledGraph {
        diagram,
        blocks,
        channels,
    })
}

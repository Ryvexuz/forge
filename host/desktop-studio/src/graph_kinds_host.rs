//! Host adapter for node-graph kinds beyond the hero image material graph.
//!
//! `HostGraphKind` lists every graph family the studio knows about. `Image`
//! and `Math` resolve to the kinds `nodegraph` ships (`nodegraph::kinds::image`
//! and `nodegraph::kinds::math`); `Audio` and `Geometry` fail closed with an
//! explicit message because `nodegraph` ships no such kinds yet.
//!
//! `MathGraph` opens, edits, validates and evaluates a single-kind scalar
//! graph. `nodegraph` has no typed scalar-to-image conversion kind, so math
//! graphs never mix with image nodes: a document holding both is refused.
//! Bounds match the material adapter: at most 64 nodes with IDs below 64, and
//! at most 16 KiB of canonical `.bsg` text.
use nodegraph::{
    eval::{EvalError, Evaluator},
    format::{self, FormatError},
    graph::{Graph, GraphError, NodeId, PortDir, Position},
    kind::{KindRegistry, NodeError},
    kinds::{image::IMAGE_TYPES, math::MATH_TYPES},
    subgraph::ASSET_PREFIX,
    value::Value,
};
use std::{collections::BTreeMap, fmt};

/// Node limit shared with the material graph adapter.
pub const MAX_NODES: usize = 64;
/// Document size limit shared with the material graph adapter.
pub const MAX_BYTES: usize = 16 * 1024;
/// The output port every `math.*` kind exposes.
pub const MATH_OUTPUT_PORT: &str = "out";

const GRAPH_HEADER: &str = "schema=1\nkind=graph\nnodes\n";
const SUBGRAPH_HEADER: &str = "schema=1\nkind=subgraph\nnodes\n";

/// Graph families the host can be asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HostGraphKind {
    Image,
    Math,
    Audio,
    Geometry,
}

impl HostGraphKind {
    /// Every family in registry order, supported first.
    pub const ALL: [HostGraphKind; 4] = [Self::Image, Self::Math, Self::Audio, Self::Geometry];

    /// The lowercase name used by script verbs such as `graph_new kind=math`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Math => "math",
            Self::Audio => "audio",
            Self::Geometry => "geometry",
        }
    }

    /// Resolves a lowercase family name; unknown names fail closed.
    pub fn parse(name: &str) -> Result<Self, GraphKindsError> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.name() == name)
            .ok_or_else(|| GraphKindsError::UnknownFamily(name.to_owned()))
    }

    /// The family a `type_name` such as `math.add` belongs to, by prefix.
    pub fn of_type(type_name: &str) -> Option<Self> {
        let (prefix, rest) = type_name.split_once('.')?;
        if rest.is_empty() {
            return None;
        }
        Self::ALL.into_iter().find(|kind| kind.name() == prefix)
    }

    pub fn is_supported(self) -> bool {
        matches!(self, Self::Image | Self::Math)
    }

    /// The registered node type names, or the unsupported-family error.
    pub fn node_types(self) -> Result<&'static [&'static str], GraphKindsError> {
        match self {
            Self::Image => Ok(&IMAGE_TYPES),
            Self::Math => Ok(&MATH_TYPES),
            Self::Audio | Self::Geometry => Err(GraphKindsError::Unsupported(self)),
        }
    }

    /// A `nodegraph` registry holding only this family's kinds.
    pub fn registry(self) -> Result<KindRegistry, GraphKindsError> {
        let mut registry = KindRegistry::new();
        let result = match self {
            Self::Image => nodegraph::kinds::image::register(&mut registry),
            Self::Math => nodegraph::kinds::math::register(&mut registry),
            Self::Audio | Self::Geometry => return Err(GraphKindsError::Unsupported(self)),
        };
        result.map_err(GraphKindsError::Registry)?;
        Ok(registry)
    }
}

impl fmt::Display for HostGraphKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// One registry row: a family, whether it is usable, and its kinds or reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphKindEntry {
    pub kind: HostGraphKind,
    pub supported: bool,
    pub node_types: Vec<&'static str>,
    pub message: Option<String>,
}

/// Lists every family, including the unsupported ones with their reason.
pub fn registry_listing() -> Vec<GraphKindEntry> {
    HostGraphKind::ALL
        .into_iter()
        .map(|kind| match kind.node_types() {
            Ok(types) => GraphKindEntry {
                kind,
                supported: true,
                node_types: types.to_vec(),
                message: None,
            },
            Err(error) => GraphKindEntry {
                kind,
                supported: false,
                node_types: Vec::new(),
                message: Some(error.to_string()),
            },
        })
        .collect()
}

/// Every way the adapter refuses a request.
#[derive(Clone, Debug, PartialEq)]
pub enum GraphKindsError {
    UnknownFamily(String),
    Unsupported(HostGraphKind),
    Registry(NodeError),
    TooLarge {
        bytes: usize,
    },
    TooManyNodes,
    NodeIdOutOfRange(u64),
    Malformed(String),
    UnknownKind(String),
    UnsupportedNode(String),
    MixedKinds {
        expected: HostGraphKind,
        found: String,
    },
    LinkedAsset(String),
    InputExport(String),
    Format(FormatError),
    Graph(GraphError),
    Cycle {
        from: NodeId,
        to: NodeId,
    },
    UnconnectedInput {
        node: NodeId,
        port: String,
    },
    Empty,
    Eval(EvalError),
    NotScalar {
        node: NodeId,
    },
    F32Range {
        name: String,
        value: f64,
    },
}

impl fmt::Display for GraphKindsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFamily(name) => write!(
                f,
                "unknown graph kind '{name}': expected image, math, audio or geometry"
            ),
            Self::Unsupported(kind) => write!(
                f,
                "{kind} graphs are not supported: nodegraph ships no {kind} node kinds yet"
            ),
            Self::Registry(error) => write!(f, "graph kind registry failed: {error}"),
            Self::TooLarge { bytes } => write!(
                f,
                "graph document is {bytes} bytes; the limit is {MAX_BYTES} bytes (16 KiB)"
            ),
            Self::TooManyNodes => write!(f, "graph limit is {MAX_NODES} nodes"),
            Self::NodeIdOutOfRange(id) => {
                write!(f, "graph node ID {id} is out of range 0..{MAX_NODES}")
            }
            Self::Malformed(why) => write!(f, "malformed graph document: {why}"),
            Self::UnknownKind(name) => write!(f, "unknown node kind {name}"),
            Self::UnsupportedNode(name) => write!(
                f,
                "node kind {name} is not supported: nodegraph ships no {} node kinds yet",
                name.split('.').next().unwrap_or(name)
            ),
            Self::MixedKinds { expected, found } => write!(
                f,
                "mixed graph kinds: a {expected} graph cannot hold {found}; \
                 nodegraph has no typed conversion between graph kinds"
            ),
            Self::LinkedAsset(name) => {
                write!(f, "linked group {name} is not allowed in a math graph")
            }
            Self::InputExport(name) => write!(
                f,
                "input export {name} is not allowed: a math graph must be closed"
            ),
            Self::Format(error) => write!(f, "graph text rejected: {error}"),
            Self::Graph(GraphError::Cycle { from, to }) | Self::Cycle { from, to } => {
                write!(f, "graph edge {} -> {} would create a cycle", from.0, to.0)
            }
            Self::Graph(error) => write!(f, "graph edit rejected: {error}"),
            Self::UnconnectedInput { node, port } => {
                write!(f, "node {} input {port} is not connected", node.0)
            }
            Self::Empty => write!(f, "math graph has no nodes to evaluate"),
            Self::Eval(error) => write!(f, "math graph evaluation failed: {error}"),
            Self::NotScalar { node } => write!(f, "node {} did not produce a scalar", node.0),
            Self::F32Range { name, value } => {
                write!(f, "output {name} = {value} does not fit in f32")
            }
        }
    }
}

impl std::error::Error for GraphKindsError {}

fn check_size(text: &str) -> Result<(), GraphKindsError> {
    if text.len() > MAX_BYTES {
        return Err(GraphKindsError::TooLarge { bytes: text.len() });
    }
    Ok(())
}

/// Resolves one node type against the expected family, failing closed.
fn check_type(expected: HostGraphKind, type_name: &str) -> Result<(), GraphKindsError> {
    if type_name.starts_with(ASSET_PREFIX) {
        return Err(GraphKindsError::LinkedAsset(type_name.to_owned()));
    }
    match HostGraphKind::of_type(type_name) {
        Some(family) if family == expected => {
            if expected.node_types()?.contains(&type_name) {
                Ok(())
            } else {
                Err(GraphKindsError::UnknownKind(type_name.to_owned()))
            }
        }
        Some(family) if !family.is_supported() => {
            Err(GraphKindsError::UnsupportedNode(type_name.to_owned()))
        }
        Some(family) if family.node_types()?.contains(&type_name) => {
            Err(GraphKindsError::MixedKinds {
                expected,
                found: type_name.to_owned(),
            })
        }
        _ => Err(GraphKindsError::UnknownKind(type_name.to_owned())),
    }
}

fn check_id(id: NodeId) -> Result<(), GraphKindsError> {
    if id.0 >= MAX_NODES as u64 {
        return Err(GraphKindsError::NodeIdOutOfRange(id.0));
    }
    Ok(())
}

/// Bounds and kind checks on raw text before `nodegraph` parses it, so an
/// oversized or foreign document never reaches the parser.
fn preflight(text: &str, expected: HostGraphKind) -> Result<(), GraphKindsError> {
    check_size(text)?;
    let body = text
        .strip_prefix(GRAPH_HEADER)
        .or_else(|| text.strip_prefix(SUBGRAPH_HEADER))
        .ok_or_else(|| GraphKindsError::Malformed("expected a schema 1 graph header".into()))?;
    let mut nodes = 0usize;
    for line in body.split_terminator('\n') {
        if line == "edges" {
            return Ok(());
        }
        nodes += 1;
        if nodes > MAX_NODES {
            return Err(GraphKindsError::TooManyNodes);
        }
        let mut cols = line.splitn(3, ',');
        let (Some(raw_id), Some(type_name), Some(_)) = (cols.next(), cols.next(), cols.next())
        else {
            return Err(GraphKindsError::Malformed(format!(
                "bad node line '{line}'"
            )));
        };
        let id = raw_id
            .parse::<u64>()
            .map_err(|_| GraphKindsError::Malformed(format!("bad node ID '{raw_id}'")))?;
        check_id(NodeId(id))?;
        check_type(expected, type_name)?;
    }
    Err(GraphKindsError::Malformed("missing edges section".into()))
}

fn graph_error(error: GraphError) -> GraphKindsError {
    match error {
        GraphError::Cycle { from, to } => GraphKindsError::Cycle { from, to },
        other => GraphKindsError::Graph(other),
    }
}

fn format_error(error: FormatError) -> GraphKindsError {
    match error {
        FormatError::Graph {
            error: GraphError::Cycle { from, to },
            ..
        } => GraphKindsError::Cycle { from, to },
        FormatError::Graph {
            error: GraphError::Kind(NodeError::UnknownType(name)),
            ..
        } => GraphKindsError::UnknownKind(name),
        other => GraphKindsError::Format(other),
    }
}

/// A bounded, closed scalar graph built only from `math.*` kinds.
pub struct MathGraph {
    registry: KindRegistry,
    graph: Graph,
}

impl fmt::Debug for MathGraph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MathGraph")
            .field("graph", &self.graph)
            .finish_non_exhaustive()
    }
}

impl MathGraph {
    /// An empty math graph (`graph_new kind=math`).
    pub fn new() -> Result<Self, GraphKindsError> {
        Ok(Self {
            registry: HostGraphKind::Math.registry()?,
            graph: Graph::new(),
        })
    }

    /// Opens canonical `.bsg` text: preflight bounds and kinds, then parse and validate.
    pub fn open(text: &str) -> Result<Self, GraphKindsError> {
        preflight(text, HostGraphKind::Math)?;
        let registry = HostGraphKind::Math.registry()?;
        let graph = format::parse(text, &registry).map_err(format_error)?;
        let doc = Self { registry, graph };
        doc.validate()?;
        Ok(doc)
    }

    /// Adopts an in-memory graph after the same checks as [`MathGraph::open`].
    pub fn from_graph(graph: Graph) -> Result<Self, GraphKindsError> {
        let doc = Self {
            registry: HostGraphKind::Math.registry()?,
            graph,
        };
        doc.validate()?;
        doc.to_text()?;
        Ok(doc)
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }

    pub fn node_count(&self) -> usize {
        self.graph.node_count()
    }

    /// Adds a `math.*` node at the next grid slot. `params` follow the kind's
    /// parameter order: `math.constant` takes `[value]`, `math.clamp` takes `[lo, hi]`.
    pub fn add_node(&mut self, type_name: &str, params: &[f64]) -> Result<NodeId, GraphKindsError> {
        check_type(HostGraphKind::Math, type_name)?;
        let id = (0..MAX_NODES as u64)
            .map(NodeId)
            .find(|id| self.graph.node(*id).is_none())
            .ok_or(GraphKindsError::TooManyNodes)?;
        let slot = id.0 as usize;
        let position = Position {
            x: ((slot % 4) * 212) as f32,
            y: ((slot / 4) * 112) as f32,
        };
        let values = params.iter().copied().map(Value::F64).collect();
        self.graph
            .add_node_with_id(&self.registry, id, type_name, values, position)
            .map_err(graph_error)?;
        Ok(id)
    }

    /// Connects `from.out` to `to.port`; cycles and occupied inputs are refused.
    pub fn connect(&mut self, from: NodeId, to: NodeId, port: &str) -> Result<(), GraphKindsError> {
        self.graph
            .connect(from, MATH_OUTPUT_PORT, to, port)
            .map_err(graph_error)
    }

    /// Sets a scalar parameter such as `value`, `lo` or `hi`.
    pub fn set_param(
        &mut self,
        node: NodeId,
        name: &str,
        value: f64,
    ) -> Result<(), GraphKindsError> {
        self.graph
            .set_param(node, name, Value::F64(value))
            .map(drop)
            .map_err(graph_error)
    }

    /// Names a node's scalar output; exported names key [`MathGraph::evaluate`].
    pub fn export_output(&mut self, name: &str, node: NodeId) -> Result<(), GraphKindsError> {
        self.graph
            .export(name, node, MATH_OUTPUT_PORT, PortDir::Output)
            .map_err(graph_error)
    }

    /// Checks bounds, kinds and that every input is wired, so evaluation is total.
    pub fn validate(&self) -> Result<(), GraphKindsError> {
        if self.graph.node_count() > MAX_NODES {
            return Err(GraphKindsError::TooManyNodes);
        }
        if self.graph.node_count() == 0 {
            return Err(GraphKindsError::Empty);
        }
        for (id, node) in self.graph.nodes() {
            check_id(id)?;
            check_type(HostGraphKind::Math, &node.type_name)?;
            for port in &node.inputs {
                if self.graph.source_of(id, &port.name).is_none() {
                    return Err(GraphKindsError::UnconnectedInput {
                        node: id,
                        port: port.name.clone(),
                    });
                }
            }
        }
        if let Some((name, _)) = self
            .graph
            .exports()
            .iter()
            .find(|(_, export)| export.dir == PortDir::Input)
        {
            return Err(GraphKindsError::InputExport(name.clone()));
        }
        Ok(())
    }

    /// Canonical `.bsg` text, refused if it would exceed the 16 KiB bound.
    pub fn to_text(&self) -> Result<String, GraphKindsError> {
        let text = format::write(&self.graph).map_err(GraphKindsError::Format)?;
        check_size(&text)?;
        Ok(text)
    }

    /// Evaluates one node's scalar output.
    pub fn evaluate_node(&self, node: NodeId) -> Result<f64, GraphKindsError> {
        self.validate()?;
        let mut evaluator = Evaluator::new();
        self.eval_with(&mut evaluator, node)
    }

    fn eval_with(&self, evaluator: &mut Evaluator, node: NodeId) -> Result<f64, GraphKindsError> {
        match evaluator
            .evaluate(&self.graph, &self.registry, (node, MATH_OUTPUT_PORT))
            .map_err(GraphKindsError::Eval)?
        {
            Value::F64(v) => Ok(v),
            _ => Err(GraphKindsError::NotScalar { node }),
        }
    }

    /// Evaluates the graph's outputs. With output exports, keys are the export
    /// names; otherwise every sink node (no outgoing edge) is keyed by its ID.
    pub fn evaluate(&self) -> Result<BTreeMap<String, f64>, GraphKindsError> {
        self.validate()?;
        let mut evaluator = Evaluator::new();
        let mut outputs = BTreeMap::new();
        if self.graph.exports().is_empty() {
            for (id, _) in self.graph.nodes() {
                if !self.graph.edges().any(|edge| edge.from == id) {
                    outputs.insert(id.0.to_string(), self.eval_with(&mut evaluator, id)?);
                }
            }
        } else {
            for (name, export) in self.graph.exports() {
                outputs.insert(name.clone(), self.eval_with(&mut evaluator, export.node)?);
            }
        }
        Ok(outputs)
    }

    /// [`MathGraph::evaluate`] narrowed to `f32`; values outside `f32` range fail closed.
    pub fn evaluate_f32(&self) -> Result<BTreeMap<String, f32>, GraphKindsError> {
        self.evaluate()?
            .into_iter()
            .map(|(name, value)| {
                let narrow = value as f32;
                if narrow.is_finite() {
                    Ok((name, narrow))
                } else {
                    Err(GraphKindsError::F32Range { name, value })
                }
            })
            .collect()
    }
}

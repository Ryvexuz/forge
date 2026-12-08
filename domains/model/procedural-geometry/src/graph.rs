//! Typed DAG mesh graph with stable node IDs, cycle rejection, and dirty-branch evaluation tracking.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::attribute::{ScriptError, apply_face_attribute_script};
use crate::config::ProceduralConfig;
use crate::mesh::{IndexedMesh, MeshError, make_box, merge_meshes, repeat_floors, translate_mesh};

pub type NodeId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortKind {
    Mesh,
    Float,
    Int,
    Tag,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GraphValue {
    Mesh(IndexedMesh),
    Float(f64),
    Int(usize),
    Tag(String),
}

impl GraphValue {
    #[must_use]
    pub fn kind(&self) -> PortKind {
        match self {
            Self::Mesh(_) => PortKind::Mesh,
            Self::Float(_) => PortKind::Float,
            Self::Int(_) => PortKind::Int,
            Self::Tag(_) => PortKind::Tag,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum NodeOp {
    ParamFloat { name: String, value: f64 },
    ParamInt { name: String, value: usize },
    ParamTag { name: String, value: String },
    BoxPrimitive { floor_height: f64 },
    Transform { delta: [f64; 3] },
    RepeatY { step_y: f64 },
    FaceAttrScript { script: String },
    Merge,
}

impl NodeOp {
    #[must_use]
    pub fn output_kind(&self) -> PortKind {
        match self {
            Self::ParamFloat { .. } => PortKind::Float,
            Self::ParamInt { .. } => PortKind::Int,
            Self::ParamTag { .. } => PortKind::Tag,
            Self::BoxPrimitive { .. }
            | Self::Transform { .. }
            | Self::RepeatY { .. }
            | Self::FaceAttrScript { .. }
            | Self::Merge => PortKind::Mesh,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: NodeId,
    pub op: NodeOp,
    pub inputs: BTreeMap<String, NodeId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphError {
    CapacityExceeded(&'static str),
    MissingNode(NodeId),
    MissingInput(&'static str),
    TypeMismatch { expected: PortKind, got: PortKind },
    CycleDetected,
    Mesh(MeshError),
    Script(ScriptError),
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CapacityExceeded(k) => write!(f, "graph exceeds capacity `{k}`"),
            Self::MissingNode(id) => write!(f, "missing graph node {id}"),
            Self::MissingInput(slot) => write!(f, "missing required input `{slot}`"),
            Self::TypeMismatch { expected, got } => write!(f, "port type mismatch: expected {expected:?}, got {got:?}"),
            Self::CycleDetected => write!(f, "cycle rejected in DAG"),
            Self::Mesh(e) => write!(f, "mesh error: {e}"),
            Self::Script(e) => write!(f, "script error: {e}"),
        }
    }
}

impl std::error::Error for GraphError {}

impl From<MeshError> for GraphError {
    fn from(v: MeshError) -> Self {
        Self::Mesh(v)
    }
}

impl From<ScriptError> for GraphError {
    fn from(v: ScriptError) -> Self {
        Self::Script(v)
    }
}

#[derive(Debug, Clone)]
pub struct ProceduralGraph {
    next_id: NodeId,
    nodes: BTreeMap<NodeId, Node>,
    cache: BTreeMap<NodeId, GraphValue>,
    dirty: BTreeSet<NodeId>,
}

impl Default for ProceduralGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl ProceduralGraph {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: 1,
            nodes: BTreeMap::new(),
            cache: BTreeMap::new(),
            dirty: BTreeSet::new(),
        }
    }

    pub fn add_node(&mut self, op: NodeOp, cfg: &ProceduralConfig) -> Result<NodeId, GraphError> {
        if self.nodes.len() >= cfg.max_nodes {
            return Err(GraphError::CapacityExceeded("max_nodes"));
        }
        let id = self.next_id;
        self.next_id += 1;
        self.nodes.insert(
            id,
            Node {
                id,
                op,
                inputs: BTreeMap::new(),
            },
        );
        self.dirty.insert(id);
        Ok(id)
    }

    #[must_use]
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn connect(
        &mut self,
        from: NodeId,
        to: NodeId,
        input_slot: &str,
        expected_kind: PortKind,
        cfg: &ProceduralConfig,
    ) -> Result<(), GraphError> {
        let edge_count: usize = self.nodes.values().map(|n| n.inputs.len()).sum();
        if edge_count >= cfg.max_edges {
            return Err(GraphError::CapacityExceeded("max_edges"));
        }
        let from_kind = self.nodes.get(&from).ok_or(GraphError::MissingNode(from))?.op.output_kind();
        if !self.nodes.contains_key(&to) {
            return Err(GraphError::MissingNode(to));
        }
        if from_kind != expected_kind {
            return Err(GraphError::TypeMismatch {
                expected: expected_kind,
                got: from_kind,
            });
        }
        if from == to || self.is_reachable(from, to) {
            return Err(GraphError::CycleDetected);
        }
        self.nodes
            .get_mut(&to)
            .ok_or(GraphError::MissingNode(to))?
            .inputs
            .insert(input_slot.to_string(), from);
        self.mark_dirty_downstream(to);
        Ok(())
    }

    fn is_reachable(&self, target: NodeId, cur: NodeId) -> bool {
        let mut stack = vec![target];
        let mut seen = BTreeSet::new();
        while let Some(nid) = stack.pop() {
            if nid == cur {
                return true;
            }
            if !seen.insert(nid) {
                continue;
            }
            if let Some(node) = self.nodes.get(&nid) {
                for &up in node.inputs.values() {
                    stack.push(up);
                }
            }
        }
        false
    }

    fn mark_dirty_downstream(&mut self, root: NodeId) {
        let mut stack = vec![root];
        while let Some(cur) = stack.pop() {
            if !self.dirty.insert(cur) && self.cache.remove(&cur).is_none() {
                continue;
            }
            self.cache.remove(&cur);
            for (nid, node) in &self.nodes {
                if node.inputs.values().any(|&up| up == cur) {
                    stack.push(*nid);
                }
            }
        }
    }

    pub fn set_float(&mut self, id: NodeId, value: f64, cfg: &ProceduralConfig) -> Result<(), GraphError> {
        if !value.is_finite() {
            return Err(GraphError::Mesh(MeshError::NonFiniteValue));
        }
        if value < cfg.dim_min || value > cfg.dim_max {
            return Err(GraphError::Mesh(MeshError::OutOfBandDimension("dim_band")));
        }
        let node = self.nodes.get_mut(&id).ok_or(GraphError::MissingNode(id))?;
        match &mut node.op {
            NodeOp::ParamFloat { value: slot, .. } => *slot = value,
            _ => {
                return Err(GraphError::TypeMismatch {
                    expected: PortKind::Float,
                    got: node.op.output_kind(),
                });
            }
        }
        self.mark_dirty_downstream(id);
        Ok(())
    }

    pub fn set_int(&mut self, id: NodeId, value: usize, cfg: &ProceduralConfig) -> Result<(), GraphError> {
        if value < cfg.floors_min || value > cfg.floors_max {
            return Err(GraphError::Mesh(MeshError::OutOfBandDimension("floors")));
        }
        let node = self.nodes.get_mut(&id).ok_or(GraphError::MissingNode(id))?;
        match &mut node.op {
            NodeOp::ParamInt { value: slot, .. } => *slot = value,
            _ => {
                return Err(GraphError::TypeMismatch {
                    expected: PortKind::Int,
                    got: node.op.output_kind(),
                });
            }
        }
        self.mark_dirty_downstream(id);
        Ok(())
    }

    pub fn set_tag(&mut self, id: NodeId, value: String) -> Result<(), GraphError> {
        if value.is_empty() || value.len() > 64 || !value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(GraphError::Mesh(MeshError::InvalidTopology("invalid material tag".into())));
        }
        let node = self.nodes.get_mut(&id).ok_or(GraphError::MissingNode(id))?;
        match &mut node.op {
            NodeOp::ParamTag { value: slot, .. } => *slot = value,
            _ => {
                return Err(GraphError::TypeMismatch {
                    expected: PortKind::Tag,
                    got: node.op.output_kind(),
                });
            }
        }
        self.mark_dirty_downstream(id);
        Ok(())
    }

    /// Evaluates target node lazily; returns `(output_value, evaluated_node_ids)`.
    pub fn evaluate(&mut self, target: NodeId, cfg: &ProceduralConfig) -> Result<(GraphValue, Vec<NodeId>), GraphError> {
        let mut evaluated = Vec::new();
        let val = self.eval_rec(target, cfg, &mut evaluated)?;
        Ok((val, evaluated))
    }

    fn eval_rec(
        &mut self,
        id: NodeId,
        cfg: &ProceduralConfig,
        evaluated: &mut Vec<NodeId>,
    ) -> Result<GraphValue, GraphError> {
        if !self.dirty.contains(&id)
            && let Some(cached) = self.cache.get(&id)
        {
            return Ok(cached.clone());
        }
        let node = self.nodes.get(&id).ok_or(GraphError::MissingNode(id))?.clone();
        let val = match &node.op {
            NodeOp::ParamFloat { value, .. } => GraphValue::Float(*value),
            NodeOp::ParamInt { value, .. } => GraphValue::Int(*value),
            NodeOp::ParamTag { value, .. } => GraphValue::Tag(value.clone()),
            NodeOp::BoxPrimitive { floor_height } => {
                let w_id = *node.inputs.get("width").ok_or(GraphError::MissingInput("width"))?;
                let m_id = *node.inputs.get("material").ok_or(GraphError::MissingInput("material"))?;
                let w = match self.eval_rec(w_id, cfg, evaluated)? {
                    GraphValue::Float(v) => v,
                    other => return Err(GraphError::TypeMismatch { expected: PortKind::Float, got: other.kind() }),
                };
                let mat = match self.eval_rec(m_id, cfg, evaluated)? {
                    GraphValue::Tag(s) => s,
                    other => return Err(GraphError::TypeMismatch { expected: PortKind::Tag, got: other.kind() }),
                };
                GraphValue::Mesh(make_box(w, *floor_height, w, 0.0, 0, &mat, cfg)?)
            }
            NodeOp::Transform { delta } => {
                let m_id = *node.inputs.get("mesh").ok_or(GraphError::MissingInput("mesh"))?;
                let mesh = match self.eval_rec(m_id, cfg, evaluated)? {
                    GraphValue::Mesh(m) => m,
                    other => return Err(GraphError::TypeMismatch { expected: PortKind::Mesh, got: other.kind() }),
                };
                GraphValue::Mesh(translate_mesh(&mesh, *delta, cfg)?)
            }
            NodeOp::RepeatY { step_y } => {
                let m_id = *node.inputs.get("mesh").ok_or(GraphError::MissingInput("mesh"))?;
                let f_id = *node.inputs.get("floors").ok_or(GraphError::MissingInput("floors"))?;
                let mesh = match self.eval_rec(m_id, cfg, evaluated)? {
                    GraphValue::Mesh(m) => m,
                    other => return Err(GraphError::TypeMismatch { expected: PortKind::Mesh, got: other.kind() }),
                };
                let floors = match self.eval_rec(f_id, cfg, evaluated)? {
                    GraphValue::Int(k) => k,
                    other => return Err(GraphError::TypeMismatch { expected: PortKind::Int, got: other.kind() }),
                };
                GraphValue::Mesh(repeat_floors(&mesh, floors, *step_y, cfg)?)
            }
            NodeOp::FaceAttrScript { script } => {
                let m_id = *node.inputs.get("mesh").ok_or(GraphError::MissingInput("mesh"))?;
                let w_id = *node.inputs.get("width").ok_or(GraphError::MissingInput("width"))?;
                let f_id = *node.inputs.get("floors").ok_or(GraphError::MissingInput("floors"))?;
                let mesh = match self.eval_rec(m_id, cfg, evaluated)? {
                    GraphValue::Mesh(m) => m,
                    other => return Err(GraphError::TypeMismatch { expected: PortKind::Mesh, got: other.kind() }),
                };
                let w = match self.eval_rec(w_id, cfg, evaluated)? {
                    GraphValue::Float(v) => v,
                    other => return Err(GraphError::TypeMismatch { expected: PortKind::Float, got: other.kind() }),
                };
                let floors = match self.eval_rec(f_id, cfg, evaluated)? {
                    GraphValue::Int(k) => k,
                    other => return Err(GraphError::TypeMismatch { expected: PortKind::Int, got: other.kind() }),
                };
                GraphValue::Mesh(apply_face_attribute_script(&mesh, script, w, floors, cfg)?)
            }
            NodeOp::Merge => {
                let a_id = *node.inputs.get("a").ok_or(GraphError::MissingInput("a"))?;
                let b_id = *node.inputs.get("b").ok_or(GraphError::MissingInput("b"))?;
                let a = match self.eval_rec(a_id, cfg, evaluated)? {
                    GraphValue::Mesh(m) => m,
                    other => return Err(GraphError::TypeMismatch { expected: PortKind::Mesh, got: other.kind() }),
                };
                let b = match self.eval_rec(b_id, cfg, evaluated)? {
                    GraphValue::Mesh(m) => m,
                    other => return Err(GraphError::TypeMismatch { expected: PortKind::Mesh, got: other.kind() }),
                };
                GraphValue::Mesh(merge_meshes(&[a, b], cfg)?)
            }
        };
        evaluated.push(id);
        self.dirty.remove(&id);
        self.cache.insert(id, val.clone());
        Ok(val)
    }
}

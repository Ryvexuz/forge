//! Typed compositor node DAG with cycle guard and cached dirty-node evaluation.

use std::collections::BTreeMap;
use std::fmt;

use crate::grade::{apply_color_grade, ColorWheelsGrade};
use crate::image::{ImageError, ImageRgba};
use crate::keyer::{apply_chroma_key, ChromaKeyParams};

pub type NodeId = u64;

#[derive(Debug, Clone, PartialEq)]
pub enum CompOp {
    Source(ImageRgba),
    ChromaKey {
        input: NodeId,
        params: ChromaKeyParams,
    },
    ColorGrade {
        input: NodeId,
        grade: ColorWheelsGrade,
    },
    TransformOver {
        bg: NodeId,
        fg: NodeId,
        dx: f64,
        dy: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphError {
    MissingNode(NodeId),
    CycleDetected,
    NodeLimitExceeded,
    Image(ImageError),
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingNode(id) => write!(f, "missing node {id}"),
            Self::CycleDetected => write!(f, "cycle detected in compositor graph"),
            Self::NodeLimitExceeded => write!(f, "node limit exceeded"),
            Self::Image(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for GraphError {}

impl From<ImageError> for GraphError {
    fn from(v: ImageError) -> Self {
        Self::Image(v)
    }
}

pub struct CompGraph {
    max_nodes: usize,
    next_id: NodeId,
    nodes: BTreeMap<NodeId, CompOp>,
    cache: BTreeMap<NodeId, ImageRgba>,
    eval_count: usize,
}

impl CompGraph {
    #[must_use]
    pub fn new(max_nodes: usize) -> Self {
        Self {
            max_nodes,
            next_id: 1,
            nodes: BTreeMap::new(),
            cache: BTreeMap::new(),
            eval_count: 0,
        }
    }

    pub fn add_node(&mut self, op: CompOp) -> Result<NodeId, GraphError> {
        if self.nodes.len() >= self.max_nodes {
            return Err(GraphError::NodeLimitExceeded);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.nodes.insert(id, op);
        Ok(id)
    }

    pub fn set_op(&mut self, id: NodeId, op: CompOp) -> Result<(), GraphError> {
        if !self.nodes.contains_key(&id) {
            return Err(GraphError::MissingNode(id));
        }
        let mut temp = self.nodes.clone();
        temp.insert(id, op.clone());
        let mut vis = BTreeMap::new();
        check_cycle(id, &temp, &mut vis)?;
        self.nodes.insert(id, op);
        self.invalidate_dependents(id);
        Ok(())
    }

    fn invalidate_dependents(&mut self, root: NodeId) {
        self.cache.remove(&root);
        loop {
            let mut changed = false;
            for (&nid, op) in &self.nodes {
                if !self.cache.contains_key(&nid) {
                    continue;
                }
                let dirty_dep = match op {
                    CompOp::Source(_) => false,
                    CompOp::ChromaKey { input, .. } | CompOp::ColorGrade { input, .. } => {
                        !self.cache.contains_key(input)
                    }
                    CompOp::TransformOver { bg, fg, .. } => {
                        !self.cache.contains_key(bg) || !self.cache.contains_key(fg)
                    }
                };
                if dirty_dep {
                    self.cache.remove(&nid);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    pub fn eval(&mut self, root: NodeId) -> Result<ImageRgba, GraphError> {
        let mut vis = BTreeMap::new();
        check_cycle(root, &self.nodes, &mut vis)?;
        self.eval_inner(root)
    }

    fn eval_inner(&mut self, id: NodeId) -> Result<ImageRgba, GraphError> {
        if let Some(cached) = self.cache.get(&id) {
            return Ok(cached.clone());
        }
        let op = self.nodes.get(&id).ok_or(GraphError::MissingNode(id))?.clone();
        let img = match op {
            CompOp::Source(img) => img,
            CompOp::ChromaKey { input, params } => {
                let src = self.eval_inner(input)?;
                apply_chroma_key(&src, &params)
            }
            CompOp::ColorGrade { input, grade } => {
                let src = self.eval_inner(input)?;
                apply_color_grade(&src, &grade)
            }
            CompOp::TransformOver { bg, fg, dx, dy } => {
                let b = self.eval_inner(bg)?;
                let f = self.eval_inner(fg)?;
                b.composite_over(&f, dx, dy)?
            }
        };
        self.eval_count += 1;
        self.cache.insert(id, img.clone());
        Ok(img)
    }

    #[must_use]
    pub fn eval_count(&self) -> usize {
        self.eval_count
    }
}

fn check_cycle(
    id: NodeId,
    nodes: &BTreeMap<NodeId, CompOp>,
    state: &mut BTreeMap<NodeId, u8>,
) -> Result<(), GraphError> {
    match state.get(&id).copied() {
        Some(1) => return Err(GraphError::CycleDetected),
        Some(2) => return Ok(()),
        _ => {}
    }
    let op = nodes.get(&id).ok_or(GraphError::MissingNode(id))?;
    state.insert(id, 1);
    match op {
        CompOp::Source(_) => {}
        CompOp::ChromaKey { input, .. } | CompOp::ColorGrade { input, .. } => {
            check_cycle(*input, nodes, state)?;
        }
        CompOp::TransformOver { bg, fg, .. } => {
            check_cycle(*bg, nodes, state)?;
            check_cycle(*fg, nodes, state)?;
        }
    }
    state.insert(id, 2);
    Ok(())
}

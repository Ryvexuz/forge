//! A schema 1 document owns the registry and evaluator for exactly one graph.
//! The persisted graph includes node and port identities, parameters, positions
//! and exports. Caches and the last evaluation error belong to the session.

use std::collections::BTreeSet;

use crate::eval::{EvalError, EvalStats, Evaluator};
use crate::format;
use crate::graph::{Graph, GraphError, NodeId, Position};
use crate::subgraph::{
    self, ASSET_PREFIX, AssetSource, BaseKinds, INSTANCE_PARAM, Loaded, SubgraphError,
};
use crate::value::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditError {
    Graph(GraphError),
    DuplicateInstanceKey { type_name: String, key: i64 },
    InstanceKeyExhausted { type_name: String },
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for EditError {}

pub struct GraphDocument {
    loaded: Loaded,
    evaluator: Evaluator,
    last_error: Option<EvalError>,
}

impl GraphDocument {
    /// Resolve named assets from the source using the supplied base kinds.
    pub fn open(
        text: &str,
        source: &dyn AssetSource,
        base: BaseKinds<'_>,
    ) -> Result<Self, SubgraphError> {
        let loaded = subgraph::load_graph(text, source, base)?;
        loaded.validate_document()?;
        Ok(Self {
            loaded,
            evaluator: Evaluator::new(),
            last_error: None,
        })
    }

    /// Replace the complete session only after loading succeeds. Even identical
    /// node IDs and revisions can refer to different asset implementations.
    pub fn reload(
        &mut self,
        text: &str,
        source: &dyn AssetSource,
        base: BaseKinds<'_>,
    ) -> Result<(), SubgraphError> {
        *self = Self::open(text, source, base)?;
        Ok(())
    }

    /// Write canonical text. Referenced assets remain separate named documents.
    pub fn write(&self) -> Result<String, SubgraphError> {
        if !self.graph().exports().is_empty() {
            return subgraph::save_asset(self.graph());
        }
        format::write(self.graph()).map_err(|error| SubgraphError::Format {
            path: String::new(),
            error,
        })
    }

    pub fn graph(&self) -> &Graph {
        &self.loaded.graph
    }

    pub fn set_position(&mut self, id: NodeId, position: Position) -> Result<Position, GraphError> {
        self.loaded.graph.set_position(id, position)
    }

    /// Asset instance keys are unique per type and must leave room for a successor.
    /// Reject invalid keys before changing revisions or sharing an evaluator.
    pub fn set_param(&mut self, id: NodeId, name: &str, value: Value) -> Result<Value, EditError> {
        if name == INSTANCE_PARAM
            && let Value::Int(key) = &value
            && let Some(node) = self.graph().node(id)
            && node.type_name.starts_with(ASSET_PREFIX)
        {
            if *key == i64::MAX {
                return Err(EditError::InstanceKeyExhausted {
                    type_name: node.type_name.clone(),
                });
            }
            if self.graph().nodes().any(|(other, peer)| {
                other != id
                    && peer.type_name == node.type_name
                    && peer.params.first().is_some_and(|(_, v)| v == &value)
            }) {
                return Err(EditError::DuplicateInstanceKey {
                    type_name: node.type_name.clone(),
                    key: *key,
                });
            }
        }
        self.loaded
            .graph
            .set_param(id, name, value)
            .map_err(EditError::Graph)
    }

    pub fn evaluate(&mut self, id: NodeId, port: &str) -> Result<Value, EvalError> {
        let result = self
            .evaluator
            .evaluate(&self.loaded.graph, &self.loaded.registry, (id, port));
        self.last_error = result.as_ref().err().cloned();
        result
    }

    /// Error from the last demand, cleared by a successful evaluation or reload.
    pub fn last_error(&self) -> Option<&EvalError> {
        self.last_error.as_ref()
    }

    pub fn stats(&self) -> EvalStats {
        self.evaluator.stats()
    }

    pub fn dirty_nodes(&self) -> BTreeSet<NodeId> {
        self.evaluator.dirty_nodes(self.graph())
    }
}

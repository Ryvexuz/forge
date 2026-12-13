//! A schema 1 document owns the registry and evaluator for exactly one graph.
//! The persisted graph includes node and port identities, parameters, positions
//! and exports. Caches and the last evaluation error belong to the session.

use std::collections::BTreeSet;

use crate::editor::{self, Editor};
use crate::eval::{EvalError, EvalStats, Evaluator};
use crate::format;
use crate::graph::{Graph, GraphError, NodeId, Position};
use crate::history::{Command, History};
use crate::kind::KindRegistry;
use crate::subgraph::{
    self, ASSET_PREFIX, AssetSource, BaseKinds, INSTANCE_PARAM, Loaded, SubgraphError,
};
use crate::value::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditError {
    Graph(GraphError),
    Editor(editor::EditError),
    Asset(SubgraphError),
    DuplicateInstanceKey { type_name: String, key: i64 },
    InstanceKeyExhausted { type_name: String },
}

impl From<editor::EditError> for EditError {
    fn from(error: editor::EditError) -> Self {
        match error {
            editor::EditError::Graph(e) => Self::Graph(e),
            other => Self::Editor(other),
        }
    }
}

impl From<SubgraphError> for EditError {
    fn from(error: SubgraphError) -> Self {
        match error {
            SubgraphError::DuplicateInstanceKey { type_name, key } => {
                Self::DuplicateInstanceKey { type_name, key }
            }
            other => Self::Asset(other),
        }
    }
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for EditError {}

/// Retain commands, not whole graphs. Replay on a candidate so a failed
/// composite undo/redo never leaves half a rewire in the live document.
struct Batch(Vec<editor::Step>);

impl Command<Graph, editor::EditError> for Batch {
    fn apply(&mut self, graph: &mut Graph) -> Result<(), editor::EditError> {
        let mut next = graph.clone();
        for step in &mut self.0 {
            step.apply(&mut next)?;
        }
        *graph = next;
        Ok(())
    }

    fn undo(&mut self, graph: &mut Graph) -> Result<(), editor::EditError> {
        let mut next = graph.clone();
        for step in self.0.iter_mut().rev() {
            step.undo(&mut next)?;
        }
        *graph = next;
        Ok(())
    }
}

pub struct GraphDocument {
    history: History<'static, Graph, editor::EditError>,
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
            history: History::new(),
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

    /// Apply a group of editor commands as one undoable step. Inspect nodes,
    /// sockets and edges through editor.graph() while staging. Propagate command
    /// errors with ? to discard the entire edit, including any disconnect.
    pub fn edit<T>(
        &mut self,
        edit: impl FnOnce(&mut Editor<'_>) -> Result<T, editor::EditError>,
    ) -> Result<T, EditError> {
        let mut editor = Editor::staged(&self.loaded.registry, self.graph().clone());
        let result = edit(&mut editor)?;
        let (candidate, steps) = editor.finish()?;
        if !steps.is_empty() {
            self.loaded.validate_graph(&candidate)?;
            format::write(&candidate).map_err(|error| SubgraphError::Format {
                path: String::new(),
                error,
            })?;
            self.loaded.graph = candidate;
            self.history.record_applied(Box::new(Batch(steps)));
        }
        Ok(result)
    }

    /// Extract selected nodes as canonical named-asset text. Keep the editor's
    /// boundary names. Also expose unconsumed outputs so a terminal group can
    /// be reused before anything else has been connected to it.
    pub fn group_asset(&self, nodes: &[NodeId]) -> Result<String, EditError> {
        let mut editor = Editor::with_graph(&self.loaded.registry, self.graph().clone());
        for &id in nodes {
            editor.select(id, true)?;
        }
        let group = editor.group(true)?;
        Ok(subgraph::save_asset(&group)?)
    }

    /// Register a reusable named asset for Editor::add_instance. The caller
    /// supplies the same named sources on reopen. Registration is independent
    /// of graph history, so undo never removes a kind needed by redo.
    pub fn register_asset(
        &mut self,
        path: &str,
        source: &dyn AssetSource,
        base: BaseKinds<'_>,
    ) -> Result<(), SubgraphError> {
        let mut registry = KindRegistry::new();
        let handle = subgraph::load_asset(path, source, base, &mut registry)?;
        let staged = Loaded {
            graph: Graph::new(),
            registry,
            assets: vec![handle.clone()],
        };
        staged.validate_document()?;
        self.loaded
            .registry
            .add(Box::new(handle.clone()))
            .map_err(SubgraphError::Kind)?;
        self.loaded.assets.push(handle);
        Ok(())
    }

    pub fn undo(&mut self) -> Result<bool, EditError> {
        self.history
            .undo(&mut self.loaded.graph)
            .map_err(Into::into)
    }

    pub fn redo(&mut self) -> Result<bool, EditError> {
        self.history
            .redo(&mut self.loaded.graph)
            .map_err(Into::into)
    }

    pub fn undo_len(&self) -> usize {
        self.history.undo_len()
    }
    pub fn redo_len(&self) -> usize {
        self.history.redo_len()
    }

    pub fn set_position(&mut self, id: NodeId, position: Position) -> Result<Position, GraphError> {
        let old = self.loaded.graph.set_position(id, position)?;
        self.history.record_applied(Box::new(editor::MoveNode {
            node: id,
            position,
            old: Some(old),
        }));
        Ok(old)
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
        let old = self
            .loaded
            .graph
            .set_param(id, name, value.clone())
            .map_err(EditError::Graph)?;
        self.history.record_applied(Box::new(editor::SetParam {
            node: id,
            name: name.into(),
            value,
            old: Some(old.clone()),
        }));
        Ok(old)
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

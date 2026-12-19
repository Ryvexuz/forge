//! Snapshot history: undo/redo stacks and bounded named checkpoints.
//!
//! Snapshots are whole [`State`] values; bodies inside are reference-counted and immutable, so a
//! snapshot costs one map clone, not a geometry copy.

use crate::error::{ErrorCode, ModelError};
use crate::session::State;

/// Transaction operations exposed through the `tx` tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxOp {
    Checkpoint,
    Rollback,
    Undo,
    Redo,
    Reset,
    Status,
}

impl TxOp {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "checkpoint" => Some(Self::Checkpoint),
            "rollback" => Some(Self::Rollback),
            "undo" => Some(Self::Undo),
            "redo" => Some(Self::Redo),
            "reset" => Some(Self::Reset),
            "status" => Some(Self::Status),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Checkpoint => "checkpoint",
            Self::Rollback => "rollback",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::Reset => "reset",
            Self::Status => "status",
        }
    }

    /// Whether the op changes model state (needs `SceneMutate`).
    pub fn mutates(self) -> bool {
        !matches!(self, Self::Status)
    }
}

#[derive(Debug, Clone)]
pub struct TxLog {
    undo: Vec<State>,
    redo: Vec<State>,
    checkpoints: Vec<(String, State)>,
    max_undo: usize,
    max_checkpoints: usize,
}

fn tx_err(msg: impl Into<String>, hint: &str) -> ModelError {
    ModelError::new(ErrorCode::TxError, msg).with_hint(hint)
}

impl TxLog {
    pub fn new(max_undo: usize, max_checkpoints: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            checkpoints: Vec::new(),
            max_undo: max_undo.max(1),
            max_checkpoints: max_checkpoints.max(1),
        }
    }

    pub fn undo_depth(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_depth(&self) -> usize {
        self.redo.len()
    }

    pub fn checkpoint_names(&self) -> Vec<String> {
        self.checkpoints.iter().map(|(n, _)| n.clone()).collect()
    }

    /// Records `prev` as the state before a new committed change; clears redo.
    pub fn record(&mut self, prev: State) {
        self.undo.push(prev);
        if self.undo.len() > self.max_undo {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Steps back: returns the state to restore; `current` goes on the redo stack.
    pub fn undo(&mut self, current: State) -> Result<State, ModelError> {
        let prev = self
            .undo
            .pop()
            .ok_or_else(|| tx_err("nothing to undo", "check tx status first"))?;
        self.redo.push(current);
        Ok(prev)
    }

    pub fn redo(&mut self, current: State) -> Result<State, ModelError> {
        let next = self
            .redo
            .pop()
            .ok_or_else(|| tx_err("nothing to redo", "redo only follows undo"))?;
        self.undo.push(current);
        if self.undo.len() > self.max_undo {
            self.undo.remove(0);
        }
        Ok(next)
    }

    /// Saves (or replaces) a named checkpoint; the oldest one is dropped past the bound.
    pub fn checkpoint(&mut self, name: String, state: State) {
        self.checkpoints.retain(|(n, _)| *n != name);
        self.checkpoints.push((name, state));
        if self.checkpoints.len() > self.max_checkpoints {
            self.checkpoints.remove(0);
        }
    }

    /// The named checkpoint, or the most recent one.
    pub fn checkpoint_state(&self, name: Option<&str>) -> Result<State, ModelError> {
        match name {
            Some(n) => self
                .checkpoints
                .iter()
                .rev()
                .find(|(c, _)| c == n)
                .map(|(_, s)| s.clone())
                .ok_or_else(|| {
                    tx_err(
                        format!("no checkpoint named `{n}`"),
                        "tx status lists checkpoints",
                    )
                }),
            None => self
                .checkpoints
                .last()
                .map(|(_, s)| s.clone())
                .ok_or_else(|| tx_err("no checkpoints yet", "create one with tx checkpoint")),
        }
    }
}

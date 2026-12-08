//! Undo history backed by `foundation::undo::History`, without groups or poisoning.
//! Each entry is one command; there is no grouped rollback.

use foundation::undo::{
    Command as FoundationCommand, History as FoundationHistory, UndoError as FoundationUndoError,
};
use std::any::Any;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError {
    pub message: String,
}

impl CommandError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoError {
    InvalidCap,
    ApplyFailed(CommandError),
    UndoFailed(CommandError),
    RedoFailed(CommandError),
}

impl fmt::Display for UndoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCap => write!(f, "history capacity must be at least one"),
            Self::ApplyFailed(e) => write!(f, "apply failed: {e}"),
            Self::UndoFailed(e) => write!(f, "undo failed: {e}"),
            Self::RedoFailed(e) => write!(f, "redo failed: {e}"),
        }
    }
}

impl std::error::Error for UndoError {}

/// A failing apply or undo must leave the document unchanged. After successful
/// apply, undo restores the document, and apply can run again with the same effect.
pub trait Command<D> {
    /// Make the change, both initially and on redo.
    fn apply(&mut self, doc: &mut D) -> Result<(), CommandError>;
    /// Reverse a successful apply.
    fn undo(&mut self, doc: &mut D) -> Result<(), CommandError>;
    /// Absorb an already applied next command. Undo must reverse both, and apply
    /// must redo both, when returning true.
    fn merge(&mut self, next: &dyn Command<D>) -> bool {
        let _ = next;
        false
    }
    fn as_any(&self) -> &dyn Any;
}

struct CommandAdapter<D: 'static>(Box<dyn Command<D>>);

impl<D: 'static> FoundationCommand<D> for CommandAdapter<D> {
    fn apply(&mut self, doc: &mut D) -> Result<(), String> {
        self.0.apply(doc).map_err(|err| err.message)
    }

    fn undo(&mut self, doc: &mut D) -> Result<(), String> {
        self.0.undo(doc).map_err(|err| err.message)
    }

    fn try_merge(&mut self, next: &dyn FoundationCommand<D>) -> bool {
        let Some(next) = next.as_any().downcast_ref::<Self>() else {
            return false;
        };
        self.0.merge(&*next.0)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub struct History<D> {
    inner: FoundationHistory<D>,
}

impl<D> History<D> {
    pub fn new(max_entries: usize) -> Result<Self, UndoError> {
        FoundationHistory::new(max_entries)
            .map(|inner| Self { inner })
            .map_err(|err| match err {
                FoundationUndoError::InvalidCapacity => UndoError::InvalidCap,
                _ => unreachable!("History::new only returns InvalidCapacity"),
            })
    }

    /// `Ok(false)` when there is nothing to undo.
    pub fn undo(&mut self, doc: &mut D) -> Result<bool, UndoError> {
        self.inner.try_undo(doc).map_err(|err| match err {
            FoundationUndoError::CommandFailed(message) => {
                UndoError::UndoFailed(CommandError::new(message))
            }
            _ => unreachable!("mesh-kernel undo never uses groups"),
        })
    }

    /// `Ok(false)` when there is nothing to redo.
    pub fn redo(&mut self, doc: &mut D) -> Result<bool, UndoError> {
        self.inner.try_redo(doc).map_err(|err| match err {
            FoundationUndoError::CommandFailed(message) => {
                UndoError::RedoFailed(CommandError::new(message))
            }
            _ => unreachable!("mesh-kernel undo never uses groups"),
        })
    }

    pub fn undo_len(&self) -> usize {
        self.inner.undo_len()
    }

    pub fn redo_len(&self) -> usize {
        self.inner.redo_len()
    }

    pub fn can_undo(&self) -> bool {
        self.inner.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.inner.can_redo()
    }

    pub fn dropped(&self) -> u64 {
        self.inner.dropped()
    }

    pub fn break_merge(&mut self) {
        self.inner.break_merge();
    }
}

impl<D: 'static> History<D> {
    pub fn execute(&mut self, doc: &mut D, cmd: Box<dyn Command<D>>) -> Result<(), UndoError> {
        self.inner
            .execute(doc, Box::new(CommandAdapter(cmd)))
            .map_err(|err| match err {
                FoundationUndoError::CommandFailed(message) => {
                    UndoError::ApplyFailed(CommandError::new(message))
                }
                _ => unreachable!("mesh-kernel undo never uses groups"),
            })
    }
}

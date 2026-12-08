//! Reversible command and history system (`Command`, `History`) with merge, groups, and cap.

use core::fmt;
use std::collections::VecDeque;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoError {
    InvalidCapacity,
    NothingToUndo,
    NothingToRedo,
    GroupAlreadyActive,
    NoActiveGroup,
    GroupActive,
    CommandFailed(String),
}

impl fmt::Display for UndoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCapacity => write!(f, "history capacity must be at least 1"),
            Self::NothingToUndo => write!(f, "nothing to undo"),
            Self::NothingToRedo => write!(f, "nothing to redo"),
            Self::GroupAlreadyActive => write!(f, "an undo group is already active"),
            Self::NoActiveGroup => write!(f, "no undo group is active"),
            Self::GroupActive => write!(f, "cannot undo or redo while a group is open"),
            Self::CommandFailed(msg) => write!(f, "command failed: {msg}"),
        }
    }
}

impl std::error::Error for UndoError {}

pub trait Command<D> {
    fn apply(&mut self, doc: &mut D) -> Result<(), String>;
    fn undo(&mut self, doc: &mut D) -> Result<(), String>;

    /// Attempt to absorb `next` into `self` after `next` has already been applied (or before?).
    /// Contract: `History` calls `try_merge` BEFORE `next.apply()` or AFTER?
    /// Here `History` applies `next` first; if `self.try_merge(&*next)` returns `true`,
    /// `self` now represents the combined effect of `self` then `next`.
    fn try_merge(&mut self, _next: &dyn Command<D>) -> bool {
        false
    }

    fn as_any(&self) -> &dyn core::any::Any;
}

struct GroupCommand<D> {
    _label: String,
    cmds: Vec<Box<dyn Command<D>>>,
}

impl<D: 'static> Command<D> for GroupCommand<D> {
    fn apply(&mut self, doc: &mut D) -> Result<(), String> {
        for i in 0..self.cmds.len() {
            if let Err(e) = self.cmds[i].apply(doc) {
                for j in (0..i).rev() {
                    let _ = self.cmds[j].undo(doc);
                }
                return Err(e);
            }
        }
        Ok(())
    }

    fn undo(&mut self, doc: &mut D) -> Result<(), String> {
        for cmd in self.cmds.iter_mut().rev() {
            cmd.undo(doc)?;
        }
        Ok(())
    }

    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

struct ActiveGroup<D> {
    label: String,
    cmds: Vec<Box<dyn Command<D>>>,
}

pub struct History<D> {
    capacity: usize,
    undo_stack: VecDeque<Box<dyn Command<D>>>,
    redo_stack: Vec<Box<dyn Command<D>>>,
    dropped: u64,
    merge_allowed: bool,
    active_group: Option<ActiveGroup<D>>,
}

impl<D> History<D> {
    pub fn new(capacity: usize) -> Result<Self, UndoError> {
        if capacity == 0 {
            return Err(UndoError::InvalidCapacity);
        }
        Ok(Self {
            capacity,
            undo_stack: VecDeque::with_capacity(capacity.min(1024)),
            redo_stack: Vec::new(),
            dropped: 0,
            merge_allowed: false,
            active_group: None,
        })
    }

    #[inline]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    #[inline]
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn can_undo(&self) -> bool {
        self.active_group.is_none() && !self.undo_stack.is_empty()
    }

    #[inline]
    pub fn can_redo(&self) -> bool {
        self.active_group.is_none() && !self.redo_stack.is_empty()
    }

    #[inline]
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    #[inline]
    pub fn break_merge(&mut self) {
        self.merge_allowed = false;
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.active_group = None;
        self.merge_allowed = false;
    }

    pub fn execute(&mut self, doc: &mut D, mut cmd: Box<dyn Command<D>>) -> Result<(), UndoError> {
        cmd.apply(doc).map_err(UndoError::CommandFailed)?;
        self.redo_stack.clear();

        if let Some(ref mut grp) = self.active_group {
            grp.cmds.push(cmd);
            return Ok(());
        }

        if self.merge_allowed {
            if let Some(last) = self.undo_stack.back_mut() {
                if last.try_merge(&*cmd) {
                    return Ok(());
                }
            }
        }

        if self.undo_stack.len() == self.capacity {
            self.undo_stack.pop_front();
            self.dropped += 1;
        }
        self.undo_stack.push_back(cmd);
        self.merge_allowed = true;
        Ok(())
    }

    pub fn undo(&mut self, doc: &mut D) -> Result<(), UndoError> {
        if self.active_group.is_some() {
            return Err(UndoError::GroupActive);
        }
        let mut cmd = self.undo_stack.pop_back().ok_or(UndoError::NothingToUndo)?;
        if let Err(e) = cmd.undo(doc) {
            self.undo_stack.push_back(cmd);
            return Err(UndoError::CommandFailed(e));
        }
        self.redo_stack.push(cmd);
        self.merge_allowed = false;
        Ok(())
    }

    /// Undo the most recent command, returning `Ok(false)` when the undo stack is empty.
    pub fn try_undo(&mut self, doc: &mut D) -> Result<bool, UndoError> {
        if self.active_group.is_some() {
            return Err(UndoError::GroupActive);
        }
        if self.undo_stack.is_empty() {
            self.merge_allowed = false;
            return Ok(false);
        }
        self.undo(doc).map(|()| true)
    }

    pub fn redo(&mut self, doc: &mut D) -> Result<(), UndoError> {
        if self.active_group.is_some() {
            return Err(UndoError::GroupActive);
        }
        let mut cmd = self.redo_stack.pop().ok_or(UndoError::NothingToRedo)?;
        if let Err(e) = cmd.apply(doc) {
            self.redo_stack.push(cmd);
            return Err(UndoError::CommandFailed(e));
        }
        if self.undo_stack.len() == self.capacity {
            self.undo_stack.pop_front();
            self.dropped += 1;
        }
        self.undo_stack.push_back(cmd);
        self.merge_allowed = false;
        Ok(())
    }

    /// Redo the most recent undone command, returning `Ok(false)` when the redo stack is empty.
    pub fn try_redo(&mut self, doc: &mut D) -> Result<bool, UndoError> {
        if self.active_group.is_some() {
            return Err(UndoError::GroupActive);
        }
        if self.redo_stack.is_empty() {
            self.merge_allowed = false;
            return Ok(false);
        }
        self.redo(doc).map(|()| true)
    }

    pub fn begin_group(&mut self, label: impl Into<String>) -> Result<(), UndoError> {
        if self.active_group.is_some() {
            return Err(UndoError::GroupAlreadyActive);
        }
        self.active_group = Some(ActiveGroup {
            label: label.into(),
            cmds: Vec::new(),
        });
        self.merge_allowed = false;
        Ok(())
    }

    pub fn abort_group(&mut self, doc: &mut D) -> Result<(), UndoError> {
        let mut grp = self.active_group.take().ok_or(UndoError::NoActiveGroup)?;
        for cmd in grp.cmds.iter_mut().rev() {
            cmd.undo(doc).map_err(UndoError::CommandFailed)?;
        }
        self.merge_allowed = false;
        Ok(())
    }
}

impl<D: 'static> History<D> {
    pub fn commit_group(&mut self) -> Result<(), UndoError> {
        let grp = self.active_group.take().ok_or(UndoError::NoActiveGroup)?;
        if grp.cmds.is_empty() {
            return Ok(());
        }
        self.redo_stack.clear();
        if self.undo_stack.len() == self.capacity {
            self.undo_stack.pop_front();
            self.dropped += 1;
        }
        self.undo_stack.push_back(Box::new(GroupCommand {
            _label: grp.label,
            cmds: grp.cmds,
        }));
        self.merge_allowed = false;
        Ok(())
    }
}

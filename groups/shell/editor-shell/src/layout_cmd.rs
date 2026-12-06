//! Layout command history (`LayoutCommand`, `LayoutHistory`) with bounded depth and exact undo/redo.

use crate::dock::{DockError, DockTree, DropPlacement, PanelId, SplitDir};
use crate::layout_file::Layout;
use core::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutCommand {
    Split {
        mode: String,
        target: PanelId,
        dir: SplitDir,
        ratio: u32,
        kind: String,
        state: Vec<u8>,
    },
    AddTab {
        mode: String,
        target: PanelId,
        kind: String,
        state: Vec<u8>,
    },
    Move {
        mode: String,
        panel: PanelId,
        target: PanelId,
        placement: DropPlacement,
    },
    Close {
        mode: String,
        panel: PanelId,
    },
    Resize {
        mode: String,
        split_path: Vec<usize>,
        new_ratios: Vec<u32>,
    },
    SetActiveTab {
        mode: String,
        panel: PanelId,
    },
    SwitchMode {
        mode: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutCmdError {
    UnknownMode(String),
    HistoryDepthExceeded { max_depth: usize },
    Dock(DockError),
}

impl fmt::Display for LayoutCmdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownMode(m) => write!(f, "unknown mode '{m}'"),
            Self::HistoryDepthExceeded { max_depth } => {
                write!(f, "layout history depth limit {max_depth} exceeded")
            }
            Self::Dock(e) => write!(f, "dock error: {e}"),
        }
    }
}

impl std::error::Error for LayoutCmdError {}

impl From<DockError> for LayoutCmdError {
    fn from(e: DockError) -> Self {
        Self::Dock(e)
    }
}

#[derive(Debug, Clone)]
enum UndoAction {
    RestoreModeTree {
        mode: String,
        prev_tree: DockTree,
        next_tree: DockTree,
    },
    Resize {
        mode: String,
        split_path: Vec<usize>,
        old_ratios: Vec<u32>,
        new_ratios: Vec<u32>,
    },
    SetActiveTab {
        mode: String,
        prev_panel: PanelId,
        new_panel: PanelId,
    },
    SwitchMode {
        prev_mode: String,
        new_mode: String,
    },
}

/// Undo/redo history over [`Layout`] with an explicit depth limit.
#[derive(Debug, Clone)]
pub struct LayoutHistory {
    max_depth: usize,
    undo_stack: Vec<UndoAction>,
    redo_stack: Vec<UndoAction>,
}

impl LayoutHistory {
    pub fn new(max_depth: usize) -> Self {
        Self {
            max_depth,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    pub fn apply(&mut self, layout: &mut Layout, cmd: LayoutCommand) -> Result<(), LayoutCmdError> {
        if self.undo_stack.len() >= self.max_depth {
            return Err(LayoutCmdError::HistoryDepthExceeded {
                max_depth: self.max_depth,
            });
        }
        let action = match cmd {
            LayoutCommand::Split {
                mode,
                target,
                dir,
                ratio,
                kind,
                state,
            } => {
                let tree = layout
                    .perspective_mut(&mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                let prev_tree = tree.clone();
                tree.split(target, dir, ratio, kind, state)?;
                let next_tree = tree.clone();
                UndoAction::RestoreModeTree {
                    mode,
                    prev_tree,
                    next_tree,
                }
            }
            LayoutCommand::AddTab {
                mode,
                target,
                kind,
                state,
            } => {
                let tree = layout
                    .perspective_mut(&mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                let prev_tree = tree.clone();
                tree.add_tab(target, kind, state)?;
                let next_tree = tree.clone();
                UndoAction::RestoreModeTree {
                    mode,
                    prev_tree,
                    next_tree,
                }
            }
            LayoutCommand::Move {
                mode,
                panel,
                target,
                placement,
            } => {
                let tree = layout
                    .perspective_mut(&mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                let prev_tree = tree.clone();
                tree.move_panel(panel, target, placement)?;
                let next_tree = tree.clone();
                UndoAction::RestoreModeTree {
                    mode,
                    prev_tree,
                    next_tree,
                }
            }
            LayoutCommand::Close { mode, panel } => {
                let tree = layout
                    .perspective_mut(&mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                let prev_tree = tree.clone();
                tree.close(panel)?;
                let next_tree = tree.clone();
                UndoAction::RestoreModeTree {
                    mode,
                    prev_tree,
                    next_tree,
                }
            }
            LayoutCommand::Resize {
                mode,
                split_path,
                new_ratios,
            } => {
                let tree = layout
                    .perspective_mut(&mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                let old_ratios = tree.resize(&split_path, new_ratios.clone())?;
                UndoAction::Resize {
                    mode,
                    split_path,
                    old_ratios,
                    new_ratios,
                }
            }
            LayoutCommand::SetActiveTab { mode, panel } => {
                let tree = layout
                    .perspective_mut(&mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                let prev_panel = find_active_sibling_or_self(&tree.root, panel)
                    .ok_or(DockError::PanelNotFound(panel))?;
                tree.set_active_tab(panel)?;
                UndoAction::SetActiveTab {
                    mode,
                    prev_panel,
                    new_panel: panel,
                }
            }
            LayoutCommand::SwitchMode { mode } => {
                if layout.perspective(&mode).is_none() {
                    return Err(LayoutCmdError::UnknownMode(mode));
                }
                let prev_mode = core::mem::replace(&mut layout.active_mode, mode.clone());
                UndoAction::SwitchMode {
                    prev_mode,
                    new_mode: mode,
                }
            }
        };
        self.undo_stack.push(action);
        self.redo_stack.clear();
        Ok(())
    }

    pub fn undo(&mut self, layout: &mut Layout) -> Result<bool, LayoutCmdError> {
        let Some(action) = self.undo_stack.pop() else {
            return Ok(false);
        };
        match &action {
            UndoAction::RestoreModeTree { mode, prev_tree, .. } => {
                let tree = layout
                    .perspective_mut(mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                *tree = prev_tree.clone();
            }
            UndoAction::Resize {
                mode,
                split_path,
                old_ratios,
                ..
            } => {
                let tree = layout
                    .perspective_mut(mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                tree.resize(split_path, old_ratios.clone())?;
            }
            UndoAction::SetActiveTab { mode, prev_panel, .. } => {
                let tree = layout
                    .perspective_mut(mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                tree.set_active_tab(*prev_panel)?;
            }
            UndoAction::SwitchMode { prev_mode, .. } => {
                layout.active_mode = prev_mode.clone();
            }
        }
        self.redo_stack.push(action);
        Ok(true)
    }

    pub fn redo(&mut self, layout: &mut Layout) -> Result<bool, LayoutCmdError> {
        let Some(action) = self.redo_stack.pop() else {
            return Ok(false);
        };
        match &action {
            UndoAction::RestoreModeTree { mode, next_tree, .. } => {
                let tree = layout
                    .perspective_mut(mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                *tree = next_tree.clone();
            }
            UndoAction::Resize {
                mode,
                split_path,
                new_ratios,
                ..
            } => {
                let tree = layout
                    .perspective_mut(mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                tree.resize(split_path, new_ratios.clone())?;
            }
            UndoAction::SetActiveTab { mode, new_panel, .. } => {
                let tree = layout
                    .perspective_mut(mode)
                    .ok_or_else(|| LayoutCmdError::UnknownMode(mode.clone()))?;
                tree.set_active_tab(*new_panel)?;
            }
            UndoAction::SwitchMode { new_mode, .. } => {
                layout.active_mode = new_mode.clone();
            }
        }
        self.undo_stack.push(action);
        Ok(true)
    }
}

fn find_active_sibling_or_self(node: &crate::dock::DockNode, panel: PanelId) -> Option<PanelId> {
    match node {
        crate::dock::DockNode::Panel(slot) => (slot.id == panel).then_some(slot.id),
        crate::dock::DockNode::Tabs { active, tabs } => {
            if tabs.iter().any(|t| t.id == panel) {
                Some(tabs[*active].id)
            } else {
                None
            }
        }
        crate::dock::DockNode::Split { children, .. } => {
            for child in children {
                if let Some(found) = find_active_sibling_or_self(child, panel) {
                    return Some(found);
                }
            }
            None
        }
    }
}

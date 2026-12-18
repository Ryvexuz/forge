//! Dock tree, edits, and exact integer fixed-point (1/65536) rectangle layout.

use core::fmt;
use std::collections::HashSet;

/// Fixed-point denominator for split ratios (`1/65536` of parent extent).
pub const RATIO_SCALE: u32 = 65_536;

/// Minimum extent in pixels for any visible panel in `rects`.
pub const MIN_PANEL_SIZE: i32 = 8;

/// Monotonic, never-reused panel identifier within a [`DockTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PanelId(pub u64);

impl fmt::Display for PanelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Split axis for a [`DockNode::Split`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDir {
    Horizontal,
    Vertical,
}

/// Drop target zone when moving an existing panel onto another panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropPlacement {
    SplitLeft,
    SplitRight,
    SplitTop,
    SplitBottom,
    Tab,
}

/// Integer pixel rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
}

/// Leaf panel data stored inside a [`DockTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelSlot {
    pub id: PanelId,
    pub kind: String,
    pub state: Vec<u8>,
}

/// Node in a [`DockTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockNode {
    Panel(PanelSlot),
    Tabs {
        active: usize,
        tabs: Vec<PanelSlot>,
    },
    Split {
        dir: SplitDir,
        ratios: Vec<u32>,
        children: Vec<DockNode>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockError {
    PanelNotFound(PanelId),
    DuplicatePanelId(PanelId),
    InvalidRatio(u32),
    InvalidRatioSum(u32),
    RatioCountMismatch { ratios: usize, children: usize },
    EmptySplit,
    EmptyTabs,
    InvalidTabIndex { active: usize, len: usize },
    CannotCloseLastPanel,
    InvalidMoveSamePanel(PanelId),
    InvalidSplitPath,
    WindowTooSmall { width: i32, height: i32, min_size: i32 },
    InvalidIdentifier(String),
}

impl fmt::Display for DockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PanelNotFound(id) => write!(f, "panel {} not found", id.0),
            Self::DuplicatePanelId(id) => write!(f, "duplicate panel id {}", id.0),
            Self::InvalidRatio(r) => write!(f, "invalid ratio {r} (must be in 1..65536)"),
            Self::InvalidRatioSum(s) => write!(f, "split ratios sum to {s}, expected 65536"),
            Self::RatioCountMismatch { ratios, children } => {
                write!(f, "ratio count {ratios} does not match child count {children}")
            }
            Self::EmptySplit => write!(f, "split node must have at least 2 children"),
            Self::EmptyTabs => write!(f, "tabs node must have at least 1 tab"),
            Self::InvalidTabIndex { active, len } => {
                write!(f, "tab active index {active} out of range for {len} tabs")
            }
            Self::CannotCloseLastPanel => write!(f, "cannot close the last panel in a dock tree"),
            Self::InvalidMoveSamePanel(id) => write!(f, "cannot move panel {} onto itself", id.0),
            Self::InvalidSplitPath => write!(f, "invalid split path"),
            Self::WindowTooSmall { width, height, min_size } => {
                write!(f, "window or panel extent ({width}x{height}) smaller than minimum {min_size}")
            }
            Self::InvalidIdentifier(s) => write!(f, "invalid panel identifier: {s}"),
        }
    }
}

impl std::error::Error for DockError {}

/// Root dock layout tree for a single mode perspective.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockTree {
    pub root: DockNode,
    pub next_panel_id: u64,
}

impl DockTree {
    pub fn new_single(kind: impl Into<String>, state: Vec<u8>) -> Result<Self, DockError> {
        let kind = kind.into();
        validate_kind(&kind)?;
        Ok(Self {
            root: DockNode::Panel(PanelSlot {
                id: PanelId(1),
                kind,
                state,
            }),
            next_panel_id: 2,
        })
    }

    pub fn from_root(root: DockNode) -> Result<Self, DockError> {
        let mut seen = HashSet::new();
        let mut max_id = 0u64;
        validate_node(&root, &mut seen, &mut max_id)?;
        Ok(Self {
            root,
            next_panel_id: max_id.saturating_add(1),
        })
    }

    pub fn validate(&self) -> Result<(), DockError> {
        let mut seen = HashSet::new();
        let mut max_id = 0u64;
        validate_node(&self.root, &mut seen, &mut max_id)?;
        Ok(())
    }

    pub fn alloc_id(&mut self) -> PanelId {
        let id = PanelId(self.next_panel_id);
        self.next_panel_id = self.next_panel_id.saturating_add(1);
        id
    }

    pub fn panel_ids(&self) -> Vec<PanelId> {
        let mut out = Vec::new();
        collect_panel_ids(&self.root, &mut out);
        out
    }

    pub fn panel_count(&self) -> usize {
        self.panel_ids().len()
    }

    pub fn find_panel(&self, id: PanelId) -> Option<&PanelSlot> {
        find_panel_in(&self.root, id)
    }

    pub fn find_panel_mut(&mut self, id: PanelId) -> Option<&mut PanelSlot> {
        find_panel_mut_in(&mut self.root, id)
    }

    /// Ids of every panel whose `kind` equals `kind`, in depth-first order (inactive tabs included).
    pub fn panels_of_kind(&self, kind: &str) -> Vec<PanelId> {
        self.panel_ids()
            .into_iter()
            .filter(|&id| self.find_panel(id).is_some_and(|slot| slot.kind == kind))
            .collect()
    }

    /// Drag the divider between children `index` and `index + 1` of the split at `path` by
    /// `delta_px` pixels, for a split laid out over `extent_px` pixels.
    ///
    /// The move is clamped so neither neighbour shrinks below `min_px` (and never below one ratio
    /// unit); the other children keep their ratios. Returns the previous ratios.
    pub fn drag_divider(
        &mut self,
        path: &[usize],
        index: usize,
        delta_px: i32,
        extent_px: i32,
        min_px: i32,
    ) -> Result<Vec<u32>, DockError> {
        if extent_px < min_px.max(1) {
            return Err(DockError::WindowTooSmall {
                width: extent_px,
                height: extent_px,
                min_size: min_px,
            });
        }
        let mut ratios = self.split_ratios(path)?;
        if index + 1 >= ratios.len() {
            return Err(DockError::InvalidSplitPath);
        }
        let scale = i64::from(RATIO_SCALE);
        let extent = i64::from(extent_px);
        let min_ratio = ((i64::from(min_px.max(0)) * scale + extent - 1) / extent).max(1);
        let (a, b) = (i64::from(ratios[index]), i64::from(ratios[index + 1]));
        let wanted = (i64::from(delta_px) * scale).div_euclid(extent);
        // Never let either neighbour go below the minimum, even when it already started there.
        let low = (min_ratio - a).min(0);
        let high = (b - min_ratio).max(0);
        let moved = wanted.clamp(low, high);
        ratios[index] = (a + moved) as u32;
        ratios[index + 1] = (b - moved) as u32;
        self.resize(path, ratios)
    }

    /// Pixel rectangle and axis of the split node at `path` when the tree fills `width`×`height`.
    pub fn split_rect(
        &self,
        path: &[usize],
        width: i32,
        height: i32,
    ) -> Result<(SplitDir, Rect), DockError> {
        let mut rect = Rect {
            x: 0,
            y: 0,
            w: width,
            h: height,
        };
        let mut node = &self.root;
        for &child in path {
            let DockNode::Split {
                dir,
                ratios,
                children,
            } = node
            else {
                return Err(DockError::InvalidSplitPath);
            };
            node = children.get(child).ok_or(DockError::InvalidSplitPath)?;
            validate_ratios(ratios, children.len())?;
            rect = split_child_rect(*dir, ratios, rect, child);
        }
        match node {
            DockNode::Split { dir, .. } => Ok((*dir, rect)),
            _ => Err(DockError::InvalidSplitPath),
        }
    }

    pub fn split_paths(&self) -> Vec<Vec<usize>> {
        let mut out = Vec::new();
        let mut cur = Vec::new();
        collect_split_paths(&self.root, &mut cur, &mut out);
        out
    }

    pub fn split_ratios(&self, path: &[usize]) -> Result<Vec<u32>, DockError> {
        let node = node_at(&self.root, path).ok_or(DockError::InvalidSplitPath)?;
        match node {
            DockNode::Split { ratios, .. } => Ok(ratios.clone()),
            _ => Err(DockError::InvalidSplitPath),
        }
    }

    /// Split the leaf/tabs containing `target`, returning the newly created `PanelId`.
    pub fn split(
        &mut self,
        target: PanelId,
        dir: SplitDir,
        ratio: u32,
        new_kind: impl Into<String>,
        new_state: Vec<u8>,
    ) -> Result<PanelId, DockError> {
        let new_id = self.alloc_id();
        self.split_with_id(target, dir, ratio, new_id, new_kind, new_state)?;
        Ok(new_id)
    }

    pub fn split_with_id(
        &mut self,
        target: PanelId,
        dir: SplitDir,
        ratio: u32,
        new_id: PanelId,
        new_kind: impl Into<String>,
        new_state: Vec<u8>,
    ) -> Result<(), DockError> {
        if ratio == 0 || ratio >= RATIO_SCALE {
            return Err(DockError::InvalidRatio(ratio));
        }
        let new_kind = new_kind.into();
        validate_kind(&new_kind)?;
        if self.find_panel(new_id).is_some() {
            return Err(DockError::DuplicatePanelId(new_id));
        }
        if self.find_panel(target).is_none() {
            return Err(DockError::PanelNotFound(target));
        }
        if new_id.0 >= self.next_panel_id {
            self.next_panel_id = new_id.0.saturating_add(1);
        }
        let slot = PanelSlot {
            id: new_id,
            kind: new_kind,
            state: new_state,
        };
        let replaced = split_node(&mut self.root, target, dir, ratio, slot, false);
        if !replaced {
            return Err(DockError::PanelNotFound(target));
        }
        Ok(())
    }

    /// Add a new tab alongside `target`, returning the newly created `PanelId`.
    pub fn add_tab(
        &mut self,
        target: PanelId,
        new_kind: impl Into<String>,
        new_state: Vec<u8>,
    ) -> Result<PanelId, DockError> {
        let new_id = self.alloc_id();
        self.add_tab_with_id(target, new_id, new_kind, new_state)?;
        Ok(new_id)
    }

    pub fn add_tab_with_id(
        &mut self,
        target: PanelId,
        new_id: PanelId,
        new_kind: impl Into<String>,
        new_state: Vec<u8>,
    ) -> Result<(), DockError> {
        let new_kind = new_kind.into();
        validate_kind(&new_kind)?;
        if self.find_panel(new_id).is_some() {
            return Err(DockError::DuplicatePanelId(new_id));
        }
        if self.find_panel(target).is_none() {
            return Err(DockError::PanelNotFound(target));
        }
        if new_id.0 >= self.next_panel_id {
            self.next_panel_id = new_id.0.saturating_add(1);
        }
        let slot = PanelSlot {
            id: new_id,
            kind: new_kind,
            state: new_state,
        };
        let added = add_tab_node(&mut self.root, target, slot);
        if !added {
            return Err(DockError::PanelNotFound(target));
        }
        Ok(())
    }

    /// Activate the tab containing `panel_id`, returning the previous active tab index if inside a `Tabs` stack.
    pub fn set_active_tab(&mut self, panel_id: PanelId) -> Result<Option<usize>, DockError> {
        set_active_tab_node(&mut self.root, panel_id)
    }

    /// Resize a split node identified by `path` to `new_ratios`, returning the previous ratios.
    pub fn resize(&mut self, path: &[usize], new_ratios: Vec<u32>) -> Result<Vec<u32>, DockError> {
        let node = node_at_mut(&mut self.root, path).ok_or(DockError::InvalidSplitPath)?;
        match node {
            DockNode::Split { ratios, children, .. } => {
                validate_ratios(&new_ratios, children.len())?;
                let old = core::mem::replace(ratios, new_ratios);
                Ok(old)
            }
            _ => Err(DockError::InvalidSplitPath),
        }
    }

    /// Close `panel_id`, collapsing single-child splits or single-tab stacks.
    pub fn close(&mut self, panel_id: PanelId) -> Result<PanelSlot, DockError> {
        if self.panel_count() <= 1 {
            if self.find_panel(panel_id).is_some() {
                return Err(DockError::CannotCloseLastPanel);
            }
            return Err(DockError::PanelNotFound(panel_id));
        }
        remove_panel(&mut self.root, panel_id).ok_or(DockError::PanelNotFound(panel_id))
    }

    /// Move an existing `panel` onto `target` with `placement` (preserving `PanelId`, `kind`, and `state`).
    pub fn move_panel(
        &mut self,
        panel: PanelId,
        target: PanelId,
        placement: DropPlacement,
    ) -> Result<(), DockError> {
        if panel == target {
            return Err(DockError::InvalidMoveSamePanel(panel));
        }
        if self.find_panel(panel).is_none() {
            return Err(DockError::PanelNotFound(panel));
        }
        if self.find_panel(target).is_none() {
            return Err(DockError::PanelNotFound(target));
        }
        let slot = remove_panel(&mut self.root, panel).ok_or(DockError::PanelNotFound(panel))?;
        let inserted = match placement {
            DropPlacement::Tab => add_tab_node(&mut self.root, target, slot),
            DropPlacement::SplitLeft => {
                split_node(&mut self.root, target, SplitDir::Horizontal, RATIO_SCALE / 2, slot, true)
            }
            DropPlacement::SplitRight => {
                split_node(&mut self.root, target, SplitDir::Horizontal, RATIO_SCALE / 2, slot, false)
            }
            DropPlacement::SplitTop => {
                split_node(&mut self.root, target, SplitDir::Vertical, RATIO_SCALE / 2, slot, true)
            }
            DropPlacement::SplitBottom => {
                split_node(&mut self.root, target, SplitDir::Vertical, RATIO_SCALE / 2, slot, false)
            }
        };
        if !inserted {
            return Err(DockError::PanelNotFound(target));
        }
        Ok(())
    }

    /// Compute exact integer pixel rectangles for all visible panels (tiling the window with zero gap and zero overlap).
    pub fn rects(&self, width: i32, height: i32) -> Result<Vec<(PanelId, Rect)>, DockError> {
        self.rects_with_min(width, height, MIN_PANEL_SIZE)
    }

    /// Compute exact integer pixel rectangles with an explicit minimum panel extent.
    pub fn rects_with_min(
        &self,
        width: i32,
        height: i32,
        min_size: i32,
    ) -> Result<Vec<(PanelId, Rect)>, DockError> {
        if width < min_size || height < min_size {
            return Err(DockError::WindowTooSmall {
                width,
                height,
                min_size,
            });
        }
        let mut out = Vec::new();
        compute_rects(
            &self.root,
            Rect {
                x: 0,
                y: 0,
                w: width,
                h: height,
            },
            min_size,
            false,
            &mut out,
        )?;
        Ok(out)
    }

    /// Compute exact integer pixel rectangles for every panel (including inactive tabs).
    pub fn all_panel_rects(
        &self,
        width: i32,
        height: i32,
        min_size: i32,
    ) -> Result<Vec<(PanelId, Rect)>, DockError> {
        if width < min_size || height < min_size {
            return Err(DockError::WindowTooSmall {
                width,
                height,
                min_size,
            });
        }
        let mut out = Vec::new();
        compute_rects(
            &self.root,
            Rect {
                x: 0,
                y: 0,
                w: width,
                h: height,
            },
            min_size,
            true,
            &mut out,
        )?;
        Ok(out)
    }
}

pub(crate) fn validate_kind(kind: &str) -> Result<(), DockError> {
    if kind.is_empty()
        || kind.contains([' ', '\t', '\r', '\n', '\\', ':'])
        || kind.contains("..")
    {
        return Err(DockError::InvalidIdentifier(kind.to_string()));
    }
    Ok(())
}

fn validate_ratios(ratios: &[u32], children_len: usize) -> Result<(), DockError> {
    if children_len < 2 {
        return Err(DockError::EmptySplit);
    }
    if ratios.len() != children_len {
        return Err(DockError::RatioCountMismatch {
            ratios: ratios.len(),
            children: children_len,
        });
    }
    let mut sum: u32 = 0;
    for &r in ratios {
        if r == 0 || r >= RATIO_SCALE {
            return Err(DockError::InvalidRatio(r));
        }
        sum = sum.saturating_add(r);
    }
    if sum != RATIO_SCALE {
        return Err(DockError::InvalidRatioSum(sum));
    }
    Ok(())
}

fn validate_node(
    node: &DockNode,
    seen: &mut HashSet<PanelId>,
    max_id: &mut u64,
) -> Result<(), DockError> {
    match node {
        DockNode::Panel(slot) => {
            if slot.id.0 == 0 || !seen.insert(slot.id) {
                return Err(DockError::DuplicatePanelId(slot.id));
            }
            validate_kind(&slot.kind)?;
            *max_id = (*max_id).max(slot.id.0);
            Ok(())
        }
        DockNode::Tabs { active, tabs } => {
            if tabs.is_empty() {
                return Err(DockError::EmptyTabs);
            }
            if *active >= tabs.len() {
                return Err(DockError::InvalidTabIndex {
                    active: *active,
                    len: tabs.len(),
                });
            }
            for tab in tabs {
                if tab.id.0 == 0 || !seen.insert(tab.id) {
                    return Err(DockError::DuplicatePanelId(tab.id));
                }
                validate_kind(&tab.kind)?;
                *max_id = (*max_id).max(tab.id.0);
            }
            Ok(())
        }
        DockNode::Split { ratios, children, .. } => {
            validate_ratios(ratios, children.len())?;
            for child in children {
                validate_node(child, seen, max_id)?;
            }
            Ok(())
        }
    }
}

fn collect_panel_ids(node: &DockNode, out: &mut Vec<PanelId>) {
    match node {
        DockNode::Panel(slot) => out.push(slot.id),
        DockNode::Tabs { tabs, .. } => {
            for t in tabs {
                out.push(t.id);
            }
        }
        DockNode::Split { children, .. } => {
            for c in children {
                collect_panel_ids(c, out);
            }
        }
    }
}

fn find_panel_in(node: &DockNode, id: PanelId) -> Option<&PanelSlot> {
    match node {
        DockNode::Panel(slot) => (slot.id == id).then_some(slot),
        DockNode::Tabs { tabs, .. } => tabs.iter().find(|t| t.id == id),
        DockNode::Split { children, .. } => {
            for c in children {
                if let Some(found) = find_panel_in(c, id) {
                    return Some(found);
                }
            }
            None
        }
    }
}

fn find_panel_mut_in(node: &mut DockNode, id: PanelId) -> Option<&mut PanelSlot> {
    match node {
        DockNode::Panel(slot) => (slot.id == id).then_some(slot),
        DockNode::Tabs { tabs, .. } => tabs.iter_mut().find(|t| t.id == id),
        DockNode::Split { children, .. } => {
            for c in children {
                if let Some(found) = find_panel_mut_in(c, id) {
                    return Some(found);
                }
            }
            None
        }
    }
}

fn collect_split_paths(node: &DockNode, cur: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    if let DockNode::Split { children, .. } = node {
        out.push(cur.clone());
        for (idx, child) in children.iter().enumerate() {
            cur.push(idx);
            collect_split_paths(child, cur, out);
            cur.pop();
        }
    }
}

fn node_at<'a>(node: &'a DockNode, path: &[usize]) -> Option<&'a DockNode> {
    let Some((&first, rest)) = path.split_first() else {
        return Some(node);
    };
    match node {
        DockNode::Split { children, .. } => children.get(first).and_then(|c| node_at(c, rest)),
        _ => None,
    }
}

fn node_at_mut<'a>(node: &'a mut DockNode, path: &[usize]) -> Option<&'a mut DockNode> {
    let Some((&first, rest)) = path.split_first() else {
        return Some(node);
    };
    match node {
        DockNode::Split { children, .. } => children.get_mut(first).and_then(|c| node_at_mut(c, rest)),
        _ => None,
    }
}

fn node_contains(node: &DockNode, id: PanelId) -> bool {
    find_panel_in(node, id).is_some()
}

fn split_node(
    node: &mut DockNode,
    target: PanelId,
    dir: SplitDir,
    ratio: u32,
    new_slot: PanelSlot,
    new_first: bool,
) -> bool {
    match node {
        DockNode::Panel(slot) if slot.id == target => {
            let old_node = DockNode::Panel(slot.clone());
            let new_node = DockNode::Panel(new_slot);
            let (children, ratios) = if new_first {
                (vec![new_node, old_node], vec![ratio, RATIO_SCALE - ratio])
            } else {
                (vec![old_node, new_node], vec![ratio, RATIO_SCALE - ratio])
            };
            *node = DockNode::Split { dir, ratios, children };
            true
        }
        DockNode::Tabs { tabs, .. } if tabs.iter().any(|t| t.id == target) => {
            let old_node = core::mem::replace(
                node,
                DockNode::Panel(PanelSlot {
                    id: PanelId(0),
                    kind: String::new(),
                    state: Vec::new(),
                }),
            );
            let new_node = DockNode::Panel(new_slot);
            let (children, ratios) = if new_first {
                (vec![new_node, old_node], vec![ratio, RATIO_SCALE - ratio])
            } else {
                (vec![old_node, new_node], vec![ratio, RATIO_SCALE - ratio])
            };
            *node = DockNode::Split { dir, ratios, children };
            true
        }
        DockNode::Split { children, .. } => {
            for child in children {
                if node_contains(child, target) {
                    return split_node(child, target, dir, ratio, new_slot, new_first);
                }
            }
            false
        }
        _ => false,
    }
}

fn add_tab_node(node: &mut DockNode, target: PanelId, new_slot: PanelSlot) -> bool {
    match node {
        DockNode::Panel(slot) if slot.id == target => {
            let existing = slot.clone();
            *node = DockNode::Tabs {
                active: 1,
                tabs: vec![existing, new_slot],
            };
            true
        }
        DockNode::Tabs { active, tabs } if tabs.iter().any(|t| t.id == target) => {
            tabs.push(new_slot);
            *active = tabs.len() - 1;
            true
        }
        DockNode::Split { children, .. } => {
            for child in children {
                if node_contains(child, target) {
                    return add_tab_node(child, target, new_slot);
                }
            }
            false
        }
        _ => false,
    }
}

fn set_active_tab_node(node: &mut DockNode, target: PanelId) -> Result<Option<usize>, DockError> {
    match node {
        DockNode::Panel(slot) if slot.id == target => Ok(None),
        DockNode::Tabs { active, tabs } => {
            if let Some(idx) = tabs.iter().position(|t| t.id == target) {
                let prev = *active;
                *active = idx;
                Ok(Some(prev))
            } else {
                Err(DockError::PanelNotFound(target))
            }
        }
        DockNode::Split { children, .. } => {
            for child in children {
                if node_contains(child, target) {
                    return set_active_tab_node(child, target);
                }
            }
            Err(DockError::PanelNotFound(target))
        }
        _ => Err(DockError::PanelNotFound(target)),
    }
}

fn remove_panel(node: &mut DockNode, target: PanelId) -> Option<PanelSlot> {
    match node {
        DockNode::Panel(_) => None,
        DockNode::Tabs { active, tabs } => {
            let idx = tabs.iter().position(|t| t.id == target)?;
            let removed = tabs.remove(idx);
            if tabs.len() == 1 {
                let only = tabs.remove(0);
                *node = DockNode::Panel(only);
            } else if *active >= tabs.len() {
                *active = tabs.len() - 1;
            } else if idx < *active {
                *active -= 1;
            }
            Some(removed)
        }
        DockNode::Split { ratios, children, .. } => {
            for i in 0..children.len() {
                if let DockNode::Panel(slot) = &children[i] {
                    if slot.id == target {
                        let DockNode::Panel(removed) = children.remove(i) else {
                            unreachable!();
                        };
                        let removed_ratio = ratios.remove(i);
                        if children.len() == 1 {
                            let only = children.remove(0);
                            *node = only;
                        } else {
                            redistribute_ratio(ratios, removed_ratio);
                        }
                        return Some(removed);
                    }
                } else if node_contains(&children[i], target) {
                    return remove_panel(&mut children[i], target);
                }
            }
            None
        }
    }
}

fn redistribute_ratio(ratios: &mut [u32], removed_ratio: u32) {
    if ratios.is_empty() {
        return;
    }
    let remaining_sum: u64 = ratios.iter().map(|&r| r as u64).sum();
    if remaining_sum == 0 {
        let even = RATIO_SCALE / ratios.len() as u32;
        for r in ratios.iter_mut() {
            *r = even;
        }
        let sum: u32 = ratios.iter().sum();
        if let Some(last) = ratios.last_mut() {
            *last += RATIO_SCALE - sum;
        }
        return;
    }
    let mut assigned = 0u32;
    let last_idx = ratios.len() - 1;
    for r in &mut ratios[..last_idx] {
        let extra = ((removed_ratio as u64 * *r as u64) / remaining_sum) as u32;
        *r = (*r + extra).clamp(1, RATIO_SCALE - 1);
        assigned += *r;
    }
    let last_val = RATIO_SCALE.saturating_sub(assigned);
    ratios[last_idx] = last_val.max(1);
    // Ensure exact sum = RATIO_SCALE if clamping occurred.
    let total: u32 = ratios.iter().sum();
    if total > RATIO_SCALE {
        let mut excess = total - RATIO_SCALE;
        for r in ratios.iter_mut().rev() {
            if excess == 0 {
                break;
            }
            let take = (*r - 1).min(excess);
            *r -= take;
            excess -= take;
        }
    } else if total < RATIO_SCALE {
        let mut deficit = RATIO_SCALE - total;
        for r in ratios.iter_mut().rev() {
            if deficit == 0 {
                break;
            }
            let room = (RATIO_SCALE - 1).saturating_sub(*r);
            let add = room.min(deficit);
            *r += add;
            deficit -= add;
        }
    }
}

fn compute_rects(
    node: &DockNode,
    rect: Rect,
    min_size: i32,
    include_inactive_tabs: bool,
    out: &mut Vec<(PanelId, Rect)>,
) -> Result<(), DockError> {
    if rect.w < min_size || rect.h < min_size {
        return Err(DockError::WindowTooSmall {
            width: rect.w,
            height: rect.h,
            min_size,
        });
    }
    match node {
        DockNode::Panel(slot) => {
            out.push((slot.id, rect));
            Ok(())
        }
        DockNode::Tabs { active, tabs } => {
            if tabs.is_empty() {
                return Err(DockError::EmptyTabs);
            }
            if *active >= tabs.len() {
                return Err(DockError::InvalidTabIndex {
                    active: *active,
                    len: tabs.len(),
                });
            }
            if include_inactive_tabs {
                for tab in tabs {
                    out.push((tab.id, rect));
                }
            } else {
                out.push((tabs[*active].id, rect));
            }
            Ok(())
        }
        DockNode::Split {
            dir,
            ratios,
            children,
        } => {
            validate_ratios(ratios, children.len())?;
            for (idx, child) in children.iter().enumerate() {
                let child_rect = split_child_rect(*dir, ratios, rect, idx);
                compute_rects(child, child_rect, min_size, include_inactive_tabs, out)?;
            }
            Ok(())
        }
    }
}

/// Rectangle of child `idx` in a split of `rect`; the last child takes the remainder pixels.
fn split_child_rect(dir: SplitDir, ratios: &[u32], rect: Rect, idx: usize) -> Rect {
    let extent = match dir {
        SplitDir::Horizontal => rect.w,
        SplitDir::Vertical => rect.h,
    };
    let part = |r: u32| ((extent as i64 * r as i64) / (RATIO_SCALE as i64)) as i32;
    let offset: i32 = ratios[..idx].iter().map(|&r| part(r)).sum();
    let child_ext = if idx == ratios.len() - 1 {
        extent - offset
    } else {
        part(ratios[idx])
    };
    match dir {
        SplitDir::Horizontal => Rect {
            x: rect.x + offset,
            y: rect.y,
            w: child_ext,
            h: rect.h,
        },
        SplitDir::Vertical => Rect {
            x: rect.x,
            y: rect.y + offset,
            w: rect.w,
            h: child_ext,
        },
    }
}

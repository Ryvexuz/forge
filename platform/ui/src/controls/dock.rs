//! Panels in tabs and splits that people arrange themselves.
//!
//! A [`Dock`] knows its panels by name, such as `"viewport"`. What they are
//! called and what they show comes from [`DockContent`]. The arrangement is a
//! plain [`Layout`], which saves to readable JSON and comes back exactly.
//!
//! With the pointer: drag a tab to move it, drag it to an edge to split, drag
//! the line between two panels to resize them, double click it to make them
//! equal, click a tab with the middle button to close it. With the keyboard:
//!
//! | Key | |
//! |---|---|
//! | Ctrl+Tab, Ctrl+Shift+Tab | next and previous tab of this group |
//! | F6, Shift+F6 | next and previous group |
//! | Ctrl+Alt+arrow | move the tab to a new group on that side, or join the one there |
//! | arrows on a tab | the tab next to it |
//! | Delete on a tab | close it |
//! | arrows on a line between panels | move it |

use std::cell::Cell;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use egui::accesskit::Role;
use egui::style::ScrollAnimation;
use egui::{
    CursorIcon, HighlightState, Id, Key, Modifiers, Rect, Response, Sense, Stroke, Ui, UiBuilder,
    Visuals, WidgetInfo, WidgetText, pos2, vec2,
};
use egui_tiles::{
    Behavior, Container, Linear, LinearDir, SimplificationOptions, TabState, Tabs, Tile, TileId,
    Tiles, UiResponse,
};
use serde::{Deserialize, Serialize};

use super::{describe, elided, focus_ring, keep_keys, take_key, text_at};
use crate::theme::{Palette, body, size, space};
use crate::{Edit, Icon};

/// How panels are arranged. This is what gets saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// Panels on top of each other, one of them showing.
    Tabs {
        panels: Vec<String>,
        #[serde(default)]
        active: usize,
    },
    /// Next to each other, from left to right.
    Row(Vec<Part>),
    /// Below each other.
    Column(Vec<Part>),
}

/// One part of a row or column. Shares are relative to the other parts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Part {
    pub share: f32,
    pub layout: Layout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Above,
    Below,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    format: String,
    version: u32,
    layout: Option<Layout>,
}

const FORMAT: &str = "studio dock layout";
const VERSION: u32 = 1;
/// Far more than anyone arranges, but a damaged file could hold anything.
const DEEPEST: usize = 32;

impl Layout {
    /// Panels in one group. The first one shows.
    pub fn tabs<'a>(panels: impl IntoIterator<Item = &'a str>) -> Self {
        Self::Tabs {
            panels: panels.into_iter().map(str::to_owned).collect(),
            active: 0,
        }
    }

    pub fn row(parts: impl IntoIterator<Item = (f32, Self)>) -> Self {
        Self::Row(parts.into_iter().map(Part::from).collect())
    }

    pub fn column(parts: impl IntoIterator<Item = (f32, Self)>) -> Self {
        Self::Column(parts.into_iter().map(Part::from).collect())
    }

    /// All panels, in reading order.
    pub fn panels(&self) -> Vec<&str> {
        match self {
            Self::Tabs { panels, .. } => panels.iter().map(String::as_str).collect(),
            Self::Row(parts) | Self::Column(parts) => {
                parts.iter().flat_map(|part| part.layout.panels()).collect()
            }
        }
    }

    /// Keeps the panels `keep` agrees to, and leaves out groups that end up
    /// empty.
    fn filtered(self, keep: &mut dyn FnMut(&str) -> bool, depth: usize) -> Option<Self> {
        if depth > DEEPEST {
            return None;
        }
        let parts = |parts: Vec<Part>, keep: &mut dyn FnMut(&str) -> bool| -> Vec<Part> {
            parts
                .into_iter()
                .filter_map(|part| {
                    let valid = part.share.is_finite() && part.share > 0.0;
                    Some(Part {
                        share: if valid { part.share } else { 1.0 },
                        layout: part.layout.filtered(keep, depth + 1)?,
                    })
                })
                .collect()
        };
        match self {
            Self::Tabs { panels, active } => {
                let showing = panels.get(active).cloned();
                let panels: Vec<_> = panels.into_iter().filter(|panel| keep(panel)).collect();
                let active = panels
                    .iter()
                    .position(|panel| Some(panel) == showing.as_ref())
                    .unwrap_or(0);
                (!panels.is_empty()).then_some(Self::Tabs { panels, active })
            }
            Self::Row(list) => Self::joined(parts(list, keep), Self::Row),
            Self::Column(list) => Self::joined(parts(list, keep), Self::Column),
        }
    }

    fn joined(mut parts: Vec<Part>, join: fn(Vec<Part>) -> Self) -> Option<Self> {
        match parts.len() {
            0 => None,
            1 => parts.pop().map(|part| part.layout),
            _ => Some(join(parts)),
        }
    }

    /// Puts `new` next to the group that holds `panel`.
    fn split(&mut self, panel: &str, new: Self, side: Side) -> bool {
        if let Self::Tabs { panels, .. } = self {
            if !panels.iter().any(|p| p == panel) {
                return false;
            }
            let old = std::mem::replace(self, Self::Row(Vec::new()));
            let mut parts = vec![Part::from((1.0, old)), Part::from((1.0, new))];
            if matches!(side, Side::Left | Side::Above) {
                parts.reverse();
            }
            *self = match side {
                Side::Left | Side::Right => Self::Row(parts),
                Side::Above | Side::Below => Self::Column(parts),
            };
            return true;
        }
        let row = matches!(self, Self::Row(_));
        let (Self::Row(parts) | Self::Column(parts)) = self else {
            return false;
        };
        let Some(at) = parts
            .iter()
            .position(|part| part.layout.panels().contains(&panel))
        else {
            return false;
        };
        let along = row == matches!(side, Side::Left | Side::Right);
        if along && matches!(parts[at].layout, Self::Tabs { .. }) {
            // The two halve the space the group had.
            parts[at].share /= 2.0;
            let part = Part::from((parts[at].share, new));
            let after = matches!(side, Side::Right | Side::Below);
            parts.insert(at + usize::from(after), part);
            return true;
        }
        parts[at].layout.split(panel, new, side)
    }

    /// The panel that shows in the group with `panel`, and that group's size.
    fn group(&self, panel: &str) -> Option<&Vec<String>> {
        match self {
            Self::Tabs { panels, .. } => panels.iter().any(|p| p == panel).then_some(panels),
            Self::Row(parts) | Self::Column(parts) => {
                parts.iter().find_map(|part| part.layout.group(panel))
            }
        }
    }

    /// Adds `new` as the showing tab of the group with `panel`.
    fn join(&mut self, panel: &str, new: &str) -> bool {
        match self {
            Self::Tabs { panels, active } => {
                let found = panels.iter().any(|p| p == panel);
                if found {
                    panels.push(new.to_owned());
                    *active = panels.len() - 1;
                }
                found
            }
            Self::Row(parts) | Self::Column(parts) => {
                parts.iter_mut().any(|part| part.layout.join(panel, new))
            }
        }
    }

    fn build(&self, tiles: &mut Tiles<String>) -> TileId {
        match self {
            Self::Tabs { panels, active } => {
                let children: Vec<TileId> = panels
                    .iter()
                    .map(|panel| {
                        let id = tile_of(panel);
                        tiles.insert(id, Tile::Pane(panel.clone()));
                        id
                    })
                    .collect();
                let mut tabs = Tabs::new(children);
                tabs.active = tabs.children.get(*active).copied();
                tiles.insert_container(tabs)
            }
            Self::Row(parts) | Self::Column(parts) => {
                let children: Vec<TileId> =
                    parts.iter().map(|part| part.layout.build(tiles)).collect();
                let dir = if matches!(self, Self::Row(_)) {
                    LinearDir::Horizontal
                } else {
                    LinearDir::Vertical
                };
                let mut linear = Linear::new(dir, children.clone());
                for (id, part) in children.into_iter().zip(parts) {
                    linear.shares.set_share(id, part.share);
                }
                tiles.insert_container(linear)
            }
        }
    }

    fn read(tiles: &Tiles<String>, id: TileId) -> Option<Self> {
        match tiles.get(id)? {
            Tile::Pane(panel) => Some(Self::tabs([panel.as_str()])),
            Tile::Container(Container::Tabs(tabs)) => {
                let mut panels = Vec::new();
                let mut active = 0;
                for &child in &tabs.children {
                    // `simplification_options` keeps everything but panels
                    // out of tabs.
                    if let Some(panel) = tiles.get_pane(&child) {
                        if tabs.active == Some(child) {
                            active = panels.len();
                        }
                        panels.push(panel.clone());
                    }
                }
                Some(Self::Tabs { panels, active })
            }
            Tile::Container(Container::Linear(linear)) => {
                let parts = linear
                    .children
                    .iter()
                    .filter_map(|&child| {
                        Some(Part {
                            share: linear.shares[child],
                            layout: Self::read(tiles, child)?,
                        })
                    })
                    .collect();
                Some(match linear.dir {
                    LinearDir::Horizontal => Self::Row(parts),
                    LinearDir::Vertical => Self::Column(parts),
                })
            }
            // Never made here, and nothing a person does makes one.
            Tile::Container(Container::Grid(_)) => None,
        }
    }
}

impl From<(f32, Layout)> for Part {
    fn from((share, layout): (f32, Layout)) -> Self {
        Self { share, layout }
    }
}

/// The same panel always gets the same tile, so the keyboard stays on it when
/// the arrangement changes.
fn tile_of(panel: &str) -> TileId {
    let mut hasher = std::hash::DefaultHasher::new();
    panel.hash(&mut hasher);
    TileId((hasher.finish() >> 2) | (1 << 61))
}

/// What the panels are called and show.
pub trait DockContent {
    fn title(&self, panel: &str) -> String;
    fn show(&mut self, ui: &mut Ui, panel: &str);

    fn icon(&self, _panel: &str) -> Option<Icon> {
        None
    }
    fn can_close(&self, _panel: &str) -> bool {
        true
    }
    /// Work that is not saved yet shows as a dot on the tab.
    fn is_modified(&self, _panel: &str) -> bool {
        false
    }
}

/// The arrangement of panels in one window.
pub struct Dock {
    tree: egui_tiles::Tree<String>,
    /// The panel the person works in.
    active: Option<String>,
    editing: bool,
    /// Brings the keyboard to this panel's tab in the next frame.
    focus: Option<String>,
    /// The active panel whose tab was scrolled into view.
    in_view: Option<String>,
}

/// What happened in the dock in this frame.
pub struct DockOutput {
    /// Changes of the arrangement. Dragging a line is one change.
    pub edit: Edit,
    /// Panels the person closed.
    pub closed: Vec<String>,
}

impl Dock {
    pub fn new(name: &str, layout: Layout) -> Self {
        let mut dock = Self {
            tree: egui_tiles::Tree::empty(Id::unique(("dock", name))),
            active: None,
            editing: false,
            focus: None,
            in_view: None,
        };
        dock.set_layout(layout);
        dock
    }

    /// The arrangement now. `None` when every panel is closed.
    pub fn layout(&self) -> Option<Layout> {
        Layout::read(&self.tree.tiles, self.tree.root?)
    }

    /// Replaces the arrangement. A panel that is named twice shows once.
    pub fn set_layout(&mut self, layout: Layout) {
        self.set(Some(layout), &|_| true);
    }

    fn set(&mut self, layout: Option<Layout>, known: &dyn Fn(&str) -> bool) {
        let mut seen = HashSet::new();
        let layout = layout.and_then(|layout| {
            layout.filtered(
                &mut |panel| known(panel) && seen.insert(panel.to_owned()),
                0,
            )
        });
        let mut tiles = Tiles::default();
        self.tree.root = layout.map(|layout| layout.build(&mut tiles));
        self.tree.tiles = tiles;
        self.tree.simplify(&SIMPLIFY);
    }

    /// The arrangement as JSON text.
    pub fn save(&self) -> String {
        let saved = Saved {
            format: FORMAT.to_owned(),
            version: VERSION,
            layout: self.layout(),
        };
        serde_json::to_string_pretty(&saved).expect("names and numbers can always be written")
    }

    /// Brings back a saved arrangement. Panels `known` does not agree to are
    /// left out, such as those of an extension that is gone. If the text can
    /// not be read, everything stays as it is.
    pub fn restore(&mut self, text: &str, known: impl Fn(&str) -> bool) -> Result<(), String> {
        let saved: Saved =
            serde_json::from_str(text).map_err(|e| format!("The layout can not be read: {e}"))?;
        if saved.format != FORMAT {
            return Err("This is not a layout.".to_owned());
        }
        if saved.version != VERSION {
            return Err(format!(
                "The layout is from another version of Studio ({}).",
                saved.version
            ));
        }
        self.set(saved.layout, &known);
        Ok(())
    }

    pub fn is_open(&self, panel: &str) -> bool {
        self.tree.tiles.get(tile_of(panel)).is_some()
    }

    /// Whether the panel shows, and is not behind another tab.
    pub fn is_showing(&self, panel: &str) -> bool {
        let id = tile_of(panel);
        self.tree.active_tiles().contains(&id)
    }

    /// The panel the person last clicked or typed in.
    pub fn active_panel(&self) -> Option<&str> {
        self.active.as_deref()
    }

    /// Shows a panel and puts the keyboard on its tab. A closed one opens as a
    /// tab next to the active panel.
    pub fn open(&mut self, panel: &str) {
        if !self.is_open(panel) {
            let next_to = self
                .active
                .clone()
                .filter(|active| self.is_open(active))
                .or_else(|| {
                    let layout = self.layout()?;
                    layout.panels().first().map(|&panel| panel.to_owned())
                });
            let layout = match (self.layout(), next_to) {
                (Some(mut layout), Some(next_to)) => {
                    layout.join(&next_to, panel);
                    layout
                }
                _ => Layout::tabs([panel]),
            };
            self.set_layout(layout);
        }
        self.activate(panel);
        self.focus = Some(panel.to_owned());
    }

    fn activate(&mut self, panel: &str) {
        let id = tile_of(panel);
        self.tree.make_active(|tile, _| tile == id);
        self.active = Some(panel.to_owned());
    }

    /// The tab that shows when this one leaves its group.
    fn next_tab(&self, panel: &str) -> Option<String> {
        let layout = self.layout()?;
        let group = layout.group(panel)?;
        let at = group.iter().position(|p| p == panel)?;
        let previous = at.checked_sub(1).map(|at| &group[at]);
        group.get(at + 1).or(previous).cloned()
    }

    pub fn close(&mut self, panel: &str) {
        let neighbour = self.next_tab(panel);
        let was_showing = self.is_showing(panel);
        let layout = self
            .layout()
            .and_then(|layout| layout.filtered(&mut |p| p != panel, 0));
        self.set(layout, &|_| true);
        if self.active.as_deref() == Some(panel) {
            self.active = None;
        }
        if was_showing && let Some(neighbour) = neighbour {
            self.activate(&neighbour);
        }
    }

    /// Moves a panel to one side: into the group that is there, or, when it
    /// shares its group with others, into a new one.
    pub fn move_panel(&mut self, panel: &str, side: Side) {
        let Some(layout) = self.layout() else {
            return;
        };
        let Some(group) = layout.group(panel).cloned() else {
            return;
        };
        let keep_others = |layout: Layout| layout.filtered(&mut |p| p != panel, 0);
        let moved = if let Some(stays) = group.iter().find(|p| *p != panel) {
            keep_others(layout).map(|mut layout| {
                layout.split(stays, Layout::tabs([panel]), side);
                layout
            })
        } else if let Some(next) = self.neighbour(panel, side) {
            keep_others(layout).map(|mut layout| {
                layout.join(&next, panel);
                layout
            })
        } else {
            return;
        };
        let neighbour = self.next_tab(panel).filter(|_| self.is_showing(panel));
        self.set(moved, &|_| true);
        if let Some(neighbour) = neighbour {
            self.activate(&neighbour);
        }
        self.activate(panel);
        self.focus = Some(panel.to_owned());
    }

    /// The panel that shows on that side of this one.
    fn neighbour(&self, panel: &str, side: Side) -> Option<String> {
        let tiles = &self.tree.tiles;
        let from = tiles.rect(tile_of(panel))?;
        let showing = self.tree.active_tiles();
        let mut best: Option<(f32, &String)> = None;
        for id in showing {
            let (Some(other), Some(rect)) = (tiles.get_pane(&id), tiles.rect(id)) else {
                continue;
            };
            let (gap, overlap) = match side {
                Side::Left => (from.left() - rect.right(), overlap(from, rect, false)),
                Side::Right => (rect.left() - from.right(), overlap(from, rect, false)),
                Side::Above => (from.top() - rect.bottom(), overlap(from, rect, true)),
                Side::Below => (rect.top() - from.bottom(), overlap(from, rect, true)),
            };
            if other == panel || gap < -1.0 || overlap <= 0.0 {
                continue;
            }
            let score = gap - overlap / 10_000.0;
            if best.is_none_or(|(least, _)| score < least) {
                best = Some((score, other));
            }
        }
        best.map(|(_, other)| other.clone())
    }

    /// Shows the panels in all the space there is.
    pub fn show(&mut self, ui: &mut Ui, content: &mut dyn DockContent) -> DockOutput {
        let before = self.layout();
        self.keyboard(ui);
        if let Some(panel) = self.focus.take()
            && self.is_open(&panel)
        {
            let tab = tile_of(&panel).egui_id(self.tree.id());
            ui.memory_mut(|memory| memory.request_focus(tab));
        }
        let lines = self
            .tree
            .tiles
            .iter()
            .filter_map(|(&id, tile)| match tile {
                Tile::Container(Container::Linear(linear)) => Some((id, linear.children.clone())),
                _ => None,
            })
            .collect();
        let mut inside = Inside {
            content,
            tree_id: self.tree.id(),
            active: self.active.clone(),
            now_active: None,
            close: Vec::new(),
            go: None,
            before: before.clone(),
            lines,
            moved_line: Cell::new(None),
            reveal: self.active != self.in_view,
            revealed: false,
        };
        if self.tree.root.is_none() {
            let p = Palette::of(ui);
            let rect = ui.available_rect_before_wrap();
            let text = "All panels are closed. Open one from the View menu.";
            let galley = elided(ui.painter(), text, body(), p.text_weak, rect.width() - 24.0);
            let x = rect.center().x - galley.size().x / 2.0;
            text_at(ui.painter(), x, rect.center().y, galley);
        }
        self.tree.ui(&mut inside, ui);

        let Inside {
            now_active,
            close,
            go,
            moved_line,
            revealed,
            ..
        } = inside;
        if revealed {
            self.in_view.clone_from(&self.active);
        }
        if now_active.is_some() {
            self.active = now_active;
        }
        if let Some((id, index, points)) = moved_line.get() {
            self.move_line(id, index, points);
        }
        if let Some(panel) = go {
            self.activate(&panel);
            self.focus = Some(panel);
        }
        for panel in &close {
            let next = self.active.as_deref() == Some(panel);
            self.close(panel);
            if next {
                self.focus = self.active.clone();
            }
        }

        let mut edit = Edit::NONE;
        // While a tab is dragged the arrangement stays as it was.
        if self.layout() != before {
            edit.live = true;
            edit.began = !self.editing;
            self.editing = true;
            ui.ctx().request_repaint();
        }
        if self.editing && !ui.input(|input| input.pointer.any_down()) {
            edit.committed = true;
            self.editing = false;
        }
        DockOutput {
            edit,
            closed: close,
        }
    }

    fn keyboard(&mut self, ui: &Ui) {
        let ctx = ui.ctx();
        let ctrl_shift = Modifiers::COMMAND | Modifiers::SHIFT;
        let step = take_key(ctx, Modifiers::COMMAND, Key::Tab) as i64
            - take_key(ctx, ctrl_shift, Key::Tab) as i64;
        let group_step = take_key(ctx, Modifiers::NONE, Key::F6) as i64
            - take_key(ctx, Modifiers::SHIFT, Key::F6) as i64;
        let Some(layout) = self.layout() else {
            return;
        };
        let panels = layout.panels();
        let active = self
            .active
            .clone()
            .filter(|active| panels.contains(&active.as_str()))
            .or_else(|| {
                panels
                    .iter()
                    .find(|panel| self.is_showing(panel))
                    .map(|&panel| panel.to_owned())
            });
        let Some(active) = active else {
            return;
        };
        if step != 0
            && let Some(group) = layout.group(&active)
            && let Some(at) = group.iter().position(|panel| *panel == active)
        {
            let next = (at as i64 + step).rem_euclid(group.len() as i64) as usize;
            let next = group[next].clone();
            self.activate(&next);
            self.focus = Some(next);
        }
        if group_step != 0 {
            let showing: Vec<&str> = panels
                .iter()
                .copied()
                .filter(|panel| self.is_showing(panel))
                .collect();
            if let Some(at) = showing.iter().position(|panel| *panel == active) {
                let next = (at as i64 + group_step).rem_euclid(showing.len() as i64) as usize;
                let next = showing[next].to_owned();
                self.active = Some(next.clone());
                self.focus = Some(next);
            }
        }
        for (key, side) in [
            (Key::ArrowLeft, Side::Left),
            (Key::ArrowRight, Side::Right),
            (Key::ArrowUp, Side::Above),
            (Key::ArrowDown, Side::Below),
        ] {
            if take_key(ctx, Modifiers::COMMAND | Modifiers::ALT, key) > 0 {
                self.move_panel(&active, side);
            }
        }
    }

    /// Moves the line behind child `index` of a row or column.
    fn move_line(&mut self, id: TileId, index: usize, points: f32) {
        let tiles = &mut self.tree.tiles;
        let Some(Container::Linear(linear)) = tiles.get_container(id) else {
            return;
        };
        let [first, second] = [index, index + 1].map(|i| linear.children.get(i).copied());
        let (Some(first), Some(second)) = (first, second) else {
            return;
        };
        let (Some(a), Some(b)) = (tiles.rect(first), tiles.rect(second)) else {
            return;
        };
        let (a, b) = match linear.dir {
            LinearDir::Horizontal => (a.width(), b.width()),
            LinearDir::Vertical => (a.height(), b.height()),
        };
        let points = points.clamp((SMALLEST - a).min(0.0), (b - SMALLEST).max(0.0));
        if let Some(Tile::Container(Container::Linear(linear))) = tiles.get_mut(id) {
            let shares = linear.shares[first] + linear.shares[second];
            let moved = points / (a + b).max(1.0) * shares;
            linear.shares[first] += moved;
            linear.shares[second] -= moved;
        }
    }
}

fn overlap(a: Rect, b: Rect, horizontal: bool) -> f32 {
    if horizontal {
        a.right().min(b.right()) - a.left().max(b.left())
    } else {
        a.bottom().min(b.bottom()) - a.top().max(b.top())
    }
}

/// No panel gets smaller than this.
const SMALLEST: f32 = 64.0;
/// Every panel sits in a group with a tab bar, and nothing else does.
const SIMPLIFY: SimplificationOptions = SimplificationOptions {
    prune_empty_tabs: true,
    prune_empty_containers: true,
    prune_single_child_tabs: true,
    prune_single_child_containers: true,
    all_panes_must_have_tabs: true,
    join_nested_linear_containers: true,
    flatten_tabs_in_tabs: true,
};
const TAB_BAR: f32 = 26.0;
const GAP: f32 = 4.0;

struct Inside<'a> {
    content: &'a mut dyn DockContent,
    tree_id: Id,
    active: Option<String>,
    now_active: Option<String>,
    close: Vec<String>,
    /// The tab the arrow keys went to.
    go: Option<String>,
    /// The arrangement at the start of the frame.
    before: Option<Layout>,
    /// Rows and columns, to know which line is which.
    lines: Vec<(TileId, Vec<TileId>)>,
    moved_line: Cell<Option<(TileId, usize, f32)>>,
    /// The active tab has to come into view, and whether it did.
    reveal: bool,
    revealed: bool,
}

impl Behavior<String> for Inside<'_> {
    fn pane_ui(&mut self, ui: &mut Ui, _: TileId, panel: &mut String) -> UiResponse {
        let p = Palette::of(ui);
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, p.panel);
        // The panel keeps its state wherever it moves.
        let mut child = ui.new_child(
            UiBuilder::new()
                .scope_id(self.tree_id.with(("panel", panel.as_str())))
                .max_rect(rect)
                .accessibility_role(Role::TabPanel)
                .accessibility_label(self.content.title(panel)),
        );
        child.shrink_clip_rect(rect);
        describe(child.ctx(), child.scope_id(), rect, |_| {});
        self.content.show(&mut child, panel);

        let pressed = ui.input(|input| input.pointer.any_pressed());
        if pressed && ui.rect_contains_pointer(rect) {
            self.now_active = Some(panel.clone());
        }
        UiResponse::None
    }

    fn tab_title_for_pane(&mut self, panel: &String) -> WidgetText {
        self.content.title(panel).into()
    }

    fn is_tab_closable(&self, tiles: &Tiles<String>, id: TileId) -> bool {
        tiles
            .get_pane(&id)
            .is_some_and(|panel| self.content.can_close(panel))
    }

    fn tab_ui(
        &mut self,
        tiles: &mut Tiles<String>,
        ui: &mut Ui,
        id: Id,
        tile: TileId,
        state: &TabState,
    ) -> Response {
        let p = Palette::of(ui);
        let Some(panel) = tiles.get_pane(&tile).cloned() else {
            return ui.allocate_response(vec2(0.0, 0.0), Sense::hover());
        };
        let title = self.content.title(&panel);
        let icon = self.content.icon(&panel);
        let galley = elided(ui.painter(), title.as_str(), body(), p.text, 220.0);
        let icon_width = icon.map_or(0.0, |_| size::ICON + space::S);
        // For the button to close it, or the dot of work that is not saved.
        let modified = self.content.is_modified(&panel);
        let close = if state.closable || modified {
            18.0
        } else {
            0.0
        };
        let width = (10.0 + icon_width + galley.size().x.ceil() + 6.0 + close + 4.0).max(48.0);
        let (_, rect) = ui.allocate_space(vec2(width, ui.available_height()));

        let focused = ui.memory(|memory| memory.has_focus(id));
        if focused {
            let ctx = ui.ctx();
            let step = take_key(ctx, Modifiers::NONE, Key::ArrowRight) as i64
                - take_key(ctx, Modifiers::NONE, Key::ArrowLeft) as i64;
            if step != 0
                && let Some(group) = self.before.as_ref().and_then(|l| l.group(&panel))
                && let Some(at) = group.iter().position(|p| *p == panel)
            {
                let next = (at as i64 + step).rem_euclid(group.len() as i64) as usize;
                self.go = Some(group[next].clone());
            }
            if state.closable && take_key(ctx, Modifiers::NONE, Key::Delete) > 0 {
                self.now_active = Some(panel.clone());
                self.active = Some(panel.clone());
                self.close.push(panel.clone());
            }
        }
        let response = ui.interact(rect, id, Sense::click_and_drag());
        if focused {
            keep_keys(ui, id, true, false, false);
        }
        let enabled = ui.is_enabled();
        response.widget_info(|| WidgetInfo::labeled(Role::Tab, enabled, title.as_str()));
        ui.ctx()
            .accesskit_node_builder(id, |node| node.set_selected(state.active));
        if state.active && self.reveal && self.active.as_ref() == Some(&panel) {
            // A tab bar can be too narrow for all its tabs.
            ui.scroll_to_rect_animation(rect, None, ScrollAnimation::none());
            self.revealed = true;
        }
        if response.clicked() || response.drag_started() {
            self.now_active = Some(panel.clone());
        }
        if modified {
            ui.ctx()
                .accesskit_node_builder(id, |node| node.set_description("Not saved"));
        }

        let close_rect = Rect::from_center_size(
            pos2(rect.right() - 13.0, rect.center().y),
            egui::Vec2::splat(16.0),
        );
        // Only the pointer needs this button; the keyboard has Delete.
        let close_button = state.closable.then(|| {
            let response = ui.interact(close_rect, id.with("close"), Sense::CLICK);
            response.widget_info(|| {
                WidgetInfo::labeled(Role::Button, enabled, format!("Close {title}"))
            });
            response
        });
        let close_hovered = close_button.as_ref().is_some_and(Response::hovered);
        if close_button.as_ref().is_some_and(Response::clicked)
            || state.closable && response.middle_clicked()
        {
            self.close.push(panel.clone());
        }

        if ui.is_rect_visible(rect) && !state.is_being_dragged {
            let hovered = response.hovered() || close_hovered;
            let working = self.active.as_deref() == Some(panel.as_str());
            let painter = ui.painter();
            if state.active {
                painter.rect_filled(rect, 0.0, p.panel);
                let line = if working { p.accent } else { p.control_border };
                painter.rect_filled(rect.with_max_y(rect.top() + 2.0), 0.0, line);
            } else if hovered {
                painter.rect_filled(rect, 0.0, p.button_hover);
            }
            let ink = if state.active || hovered {
                p.text
            } else {
                p.text_weak
            };
            let mut x = rect.left() + 10.0;
            if let Some(icon) = icon {
                let at = Rect::from_min_size(
                    pos2(x, rect.center().y - size::ICON / 2.0),
                    egui::Vec2::splat(size::ICON),
                );
                icon.paint(painter, at, ink);
                x += size::ICON + space::S;
            }
            let galley = elided(painter, title.as_str(), body(), ink, 220.0);
            text_at(painter, x, rect.center().y, galley);
            if close_hovered {
                painter.rect_filled(close_rect, 3.0, p.button_pressed);
            }
            if modified && !hovered {
                painter.circle_filled(close_rect.center(), 3.0, ink);
            } else if state.closable && (state.active || hovered) {
                Icon::Close.paint(painter, close_rect.shrink(2.0), ink);
            }
            if focused {
                focus_ring(ui, rect);
            }
        }
        response
    }

    fn drag_ui(&mut self, tiles: &Tiles<String>, ui: &mut Ui, tile: TileId) {
        let p = Palette::of(ui);
        let title = tiles
            .get_pane(&tile)
            .map_or_else(|| "Panels".to_owned(), |panel| self.content.title(panel));
        egui::Frame::new()
            .fill(p.panel)
            .stroke(Stroke::new(1.0, p.accent))
            .corner_radius(crate::theme::RADIUS)
            .inner_margin(egui::Margin::symmetric(10, 4))
            .show(ui, |ui| ui.label(title));
    }

    /// Only tabs. The tiles would make the empty part of a bar draggable too,
    /// but as a stop for Tab without a name. [`Self::tab_bar_left_ui`] does it.
    fn is_tile_draggable(&self, tiles: &Tiles<String>, id: TileId) -> bool {
        tiles.get_pane(&id).is_some()
    }

    /// Moves a whole group by the empty part of its bar. This comes before the
    /// tabs, so they stay on top.
    fn tab_bar_left_ui(&mut self, tiles: &Tiles<String>, ui: &mut Ui, id: TileId, _: &Tabs) {
        if tiles.parent_of(id).is_none() {
            return;
        }
        let bar = self.tree_id.with((id, "bar"));
        // With clicks, so that a press alone is not a drag yet.
        let response = ui
            .interact(ui.max_rect(), bar, Sense::CLICK | Sense::DRAG)
            .on_hover_cursor(CursorIcon::Grab);
        if response.drag_started() {
            ui.set_dragged_id(id.egui_id(self.tree_id));
        }
    }

    fn tab_hover_cursor_icon(&self) -> CursorIcon {
        CursorIcon::Default
    }

    fn tab_bar_height(&self, _: &egui::Style) -> f32 {
        TAB_BAR
    }

    fn tab_bar_color(&self, visuals: &Visuals) -> egui::Color32 {
        Palette::of_visuals(visuals).bar
    }

    fn gap_width(&self, _: &egui::Style) -> f32 {
        GAP
    }

    fn min_size(&self) -> f32 {
        SMALLEST
    }

    fn cycle_tabs_with_keyboard(&self) -> bool {
        false // only works under the pointer; see `Dock::keyboard`
    }

    fn simplification_options(&self) -> SimplificationOptions {
        SIMPLIFY
    }

    /// Called for every line between two panels, which is the only place where
    /// they can get a name and listen to the keyboard.
    fn resize_stroke(&self, ui: &Ui, line: Id, state: HighlightState) -> Stroke {
        let p = Palette::of(ui);
        let found = self.lines.iter().find_map(|(id, children)| {
            (0..children.len().saturating_sub(1))
                .find(|index| ui.scope_id().with((*id, "resize", *index)) == line)
                .map(|index| (*id, index))
        });
        let focused = ui.memory(|memory| memory.has_focus(line));
        if let Some((id, index)) = found {
            let area = ui.ctx().read_response(line).map(|line| line.rect);
            describe(ui.ctx(), line, area.unwrap_or(ui.max_rect()), |node| {
                node.set_role(Role::Splitter);
                node.set_label("Resize panels");
            });
            if focused {
                keep_keys(ui, line, true, true, false);
                let ctx = ui.ctx();
                let count = |key| take_key(ctx, Modifiers::NONE, key) as f32;
                let points = 8.0
                    * (count(Key::ArrowRight) + count(Key::ArrowDown)
                        - count(Key::ArrowLeft)
                        - count(Key::ArrowUp));
                if points != 0.0 {
                    self.moved_line.set(Some((id, index, points)));
                }
            }
        }
        if focused {
            return Stroke::new(GAP, p.focus);
        }
        match state {
            HighlightState::Idle => Stroke::new(GAP, p.window),
            HighlightState::Hovered | HighlightState::Active => Stroke::new(GAP, p.accent),
        }
    }

    fn drag_preview_stroke(&self, visuals: &Visuals) -> Stroke {
        Stroke::new(2.0, Palette::of_visuals(visuals).accent)
    }

    fn drag_preview_color(&self, visuals: &Visuals) -> egui::Color32 {
        Palette::of_visuals(visuals).accent.gamma_multiply(0.25)
    }
}

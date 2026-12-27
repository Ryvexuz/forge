//! A tree that stays fast with hundreds of thousands of rows.
//!
//! The rows belong to the application, which describes them through
//! [`TreeSource`]. The tree keeps what is open, what is selected and where the
//! keyboard is in a [`TreeState`], and only works out the rows that show. It
//! never changes the source itself: renaming, moving and deleting come back as
//! a [`TreeChange`] for the application to apply and record.
//!
//! | Key | |
//! |---|---|
//! | Up, Down, Page Up, Page Down, Home, End | move; with Shift extend the selection, with Ctrl leave it |
//! | Left, Right | close or go to the parent, open or go to the first child |
//! | Space, Ctrl+Space | select this row, add or remove it |
//! | Ctrl+A | select all rows that show |
//! | Enter | open the item |
//! | F2 | rename in place |
//! | Delete | delete the selected items |
//! | Alt+Up, Alt+Down | move the selected items among their siblings |
//! | Alt+Left, Alt+Right | move them out of their parent, or into the item above |
//! | Ctrl+Shift+D | pick the selected items up, to drop them on another control |
//! | letters | go to the next row that starts with them |
//!
//! Dragging a row moves the selected items. Dragging from the empty space below
//! the rows selects with a rectangle.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Debug;
use std::hash::Hash;

use egui::accesskit::{Action, Role};
use egui::{
    CursorIcon, Id, Key, Modifiers, PointerButton, Rect, Response, Sense, Stroke, StrokeKind, Ui,
    UiBuilder, WidgetInfo, pos2, vec2,
};

use super::band::Band;
use super::drag::{self, Carried};
use super::scroll::{RowScroll, Rows, scroll_at_edges, show_rows};
use super::text::{TextField, select_all};
use super::{TypeAhead, describe, elided, focus_ring, keep_keys, starts_with, take_key, text_at};
use crate::theme::{Palette, RADIUS, body, size, space};
use crate::{Edit, Icon};

/// What the tree shows. Keys must stay the same while an item exists.
pub trait TreeSource {
    type Key: Copy + Eq + Hash + Debug + Send + Sync + 'static;

    /// A number that changes whenever items appear, disappear or move.
    fn revision(&self) -> u64;
    /// Adds the children of an item, or the top items, in order.
    fn children(&self, parent: Option<Self::Key>, out: &mut Vec<Self::Key>);
    fn has_children(&self, key: Self::Key) -> bool;
    fn parent(&self, key: Self::Key) -> Option<Self::Key>;
    fn contains(&self, key: Self::Key) -> bool;
    fn label(&self, key: Self::Key) -> Cow<'_, str>;

    fn icon(&self, _key: Self::Key) -> Option<Icon> {
        None
    }
    fn can_rename(&self, _key: Self::Key) -> bool {
        true
    }
    /// What is there to type over, if the label says more than that.
    fn name(&self, key: Self::Key) -> Cow<'_, str> {
        self.label(key)
    }
    fn can_move(&self, _key: Self::Key) -> bool {
        true
    }
    fn can_delete(&self, _key: Self::Key) -> bool {
        true
    }
    /// Whether `items` may be put under `parent`. `None` is the top level.
    fn accepts(&self, _parent: Option<Self::Key>, _items: &[Self::Key]) -> bool {
        true
    }
}

/// A change the application should make. Each one is one undo step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeChange<K> {
    Rename {
        key: K,
        name: String,
    },
    /// Take `keys` out and put them, in this order, under `parent`: in front of
    /// `before`, or at the end. `before` is never one of `keys`.
    Move {
        keys: Vec<K>,
        parent: Option<K>,
        before: Option<K>,
    },
    /// Items whose parent is also deleted are left out.
    Delete {
        keys: Vec<K>,
    },
}

#[derive(Clone, Copy, Debug)]
struct Row<K> {
    key: K,
    depth: u32,
    /// Place among its siblings.
    index: u32,
    siblings: u32,
    has_children: bool,
}

/// Where a drag would put the items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target<K> {
    parent: Option<K>,
    before: Option<K>,
    /// The row and height the line is drawn at; `None` marks a whole row.
    line: Option<(usize, u32)>,
    row: usize,
}

#[derive(Clone, Debug)]
struct Drag<K> {
    keys: Vec<K>,
    target: Option<Target<K>>,
    /// The closed item under the pointer, and since when.
    hovering: Option<(K, f64)>,
    /// They may be moved inside the tree, not only out of it.
    movable: bool,
}

/// Something from another control that is held over the tree.
#[derive(Clone, Copy, Debug)]
struct Guest<K> {
    target: Option<Target<K>>,
    hovering: Option<(K, f64)>,
}

/// Rows being selected with a rectangle.
#[derive(Clone, Debug)]
struct Pulling<K> {
    band: Band,
    /// What was selected before.
    before: HashSet<K>,
    /// Whether that stays selected.
    add: bool,
    rows: std::ops::Range<usize>,
}

#[derive(Clone, Debug)]
struct Renaming<K> {
    key: K,
    text: String,
    started: bool,
}

/// What is open and selected. Belongs to the application, so it can be saved.
#[derive(Clone, Debug)]
pub struct TreeState<K> {
    expanded: HashSet<K>,
    selected: HashSet<K>,
    /// Where a Shift selection began.
    anchor: Option<K>,
    cursor: Option<K>,
    pub scroll: RowScroll,
    rows: Vec<Row<K>>,
    /// The source revision the rows were made from.
    built_for: Option<u64>,
    cursor_row: Option<usize>,
    reveal: bool,
    /// The row pressed, and whether letting go should select only it.
    pressed: Option<(K, bool)>,
    drag: Option<Drag<K>>,
    guest: Option<Guest<K>>,
    pulling: Option<Pulling<K>>,
    renaming: Option<Renaming<K>>,
    typed: TypeAhead,
}

impl<K> Default for TreeState<K> {
    fn default() -> Self {
        Self {
            expanded: HashSet::new(),
            selected: HashSet::new(),
            anchor: None,
            cursor: None,
            scroll: RowScroll::default(),
            rows: Vec::new(),
            built_for: None,
            cursor_row: None,
            reveal: false,
            pressed: None,
            drag: None,
            guest: None,
            pulling: None,
            renaming: None,
            typed: TypeAhead::default(),
        }
    }
}

impl<K: Copy + Eq + Hash> TreeState<K> {
    pub fn is_expanded(&self, key: K) -> bool {
        self.expanded.contains(&key)
    }

    pub fn set_expanded(&mut self, key: K, expanded: bool) {
        let changed = if expanded {
            self.expanded.insert(key)
        } else {
            self.expanded.remove(&key)
        };
        if changed {
            self.built_for = None;
        }
    }

    pub fn is_selected(&self, key: K) -> bool {
        self.selected.contains(&key)
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    /// The selected items, in the order they show.
    pub fn selected(&self) -> impl Iterator<Item = K> + '_ {
        self.rows
            .iter()
            .map(|row| row.key)
            .filter(|key| self.selected.contains(key))
    }

    /// The row the keyboard is on.
    pub fn cursor(&self) -> Option<K> {
        self.cursor
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Selects one item, opens everything above it and brings it into view.
    pub fn select<S: TreeSource<Key = K>>(&mut self, source: &S, key: K) {
        let mut parent = source.parent(key);
        while let Some(above) = parent {
            self.set_expanded(above, true);
            parent = source.parent(above);
        }
        self.selected.clear();
        self.selected.insert(key);
        self.anchor = Some(key);
        self.go_to(key);
    }

    /// Selects these items and nothing else, as when they were picked in a 3D
    /// view. Opens everything above them and brings the first into view.
    pub fn select_all<S: TreeSource<Key = K>>(
        &mut self,
        source: &S,
        keys: impl IntoIterator<Item = K>,
    ) {
        self.selected.clear();
        self.anchor = None;
        for key in keys.into_iter().filter(|&key| source.contains(key)) {
            let mut parent = source.parent(key);
            while let Some(above) = parent {
                self.set_expanded(above, true);
                parent = source.parent(above);
            }
            self.selected.insert(key);
            if self.anchor.is_none() {
                self.anchor = Some(key);
                self.go_to(key);
            }
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
    }

    /// Starts typing a new name for an item, as F2 does.
    pub fn rename<S: TreeSource<Key = K>>(&mut self, source: &S, key: K) {
        self.renaming = Some(Renaming {
            key,
            text: source.name(key).into_owned(),
            started: false,
        });
        self.go_to(key);
    }

    /// Opens an item and everything below it.
    pub fn expand_all<S: TreeSource<Key = K>>(&mut self, source: &S, key: K) {
        let mut open = vec![key];
        while let Some(key) = open.pop() {
            if source.has_children(key) {
                self.expanded.insert(key);
                source.children(Some(key), &mut open);
            }
        }
        self.built_for = None;
    }

    fn go_to(&mut self, key: K) {
        self.cursor = Some(key);
        self.cursor_row = None;
        self.reveal = true;
    }

    fn rebuild<S: TreeSource<Key = K>>(&mut self, source: &S) {
        if self.built_for == Some(source.revision()) {
            return;
        }
        let new_source = self.built_for.is_some();
        self.built_for = Some(source.revision());
        self.cursor_row = None;
        if new_source {
            self.expanded.retain(|&key| source.contains(key));
        }
        self.rows.clear();
        let mut children = Vec::new();
        let mut open: Vec<Row<K>> = Vec::new();
        let push = |children: &mut Vec<K>, depth: u32, open: &mut Vec<Row<K>>| {
            let siblings = children.len() as u32;
            for (index, key) in children.drain(..).enumerate().rev() {
                open.push(Row {
                    key,
                    depth,
                    index: index as u32,
                    siblings,
                    has_children: source.has_children(key),
                });
            }
        };
        source.children(None, &mut children);
        push(&mut children, 0, &mut open);
        while let Some(row) = open.pop() {
            self.rows.push(row);
            if row.has_children && self.expanded.contains(&row.key) {
                source.children(Some(row.key), &mut children);
                push(&mut children, row.depth + 1, &mut open);
            }
        }
        // What does not show cannot be selected, or Delete would surprise.
        if !self.selected.is_empty() {
            let selected = std::mem::take(&mut self.selected);
            self.selected = self
                .rows
                .iter()
                .map(|row| row.key)
                .filter(|key| selected.contains(key))
                .collect();
        }
        if self.cursor.is_some_and(|key| !source.contains(key)) {
            self.cursor = None;
        }
        if self.anchor.is_some_and(|key| !source.contains(key)) {
            self.anchor = None;
        }
    }

    fn row_of(&self, key: K) -> Option<usize> {
        self.rows.iter().position(|row| row.key == key)
    }

    fn find_cursor(&mut self) -> Option<usize> {
        let key = self.cursor?;
        if self
            .cursor_row
            .is_none_or(|row| self.rows.get(row).is_none_or(|row| row.key != key))
        {
            self.cursor_row = self.row_of(key);
        }
        self.cursor_row
    }

    fn set_cursor(&mut self, row: usize) {
        self.cursor = Some(self.rows[row].key);
        self.cursor_row = Some(row);
        self.reveal = true;
    }

    /// Moves the cursor and selects as Shift and Ctrl say.
    fn move_to(&mut self, row: usize, modifiers: Modifiers) {
        self.set_cursor(row);
        let key = self.rows[row].key;
        if modifiers.shift {
            let anchor = self
                .anchor
                .and_then(|anchor| self.row_of(anchor))
                .unwrap_or(row);
            if !modifiers.command {
                self.selected.clear();
            }
            let range = anchor.min(row)..=anchor.max(row);
            self.selected
                .extend(self.rows[range].iter().map(|row| row.key));
            self.anchor = Some(self.rows[anchor].key);
        } else if !modifiers.command {
            self.selected.clear();
            self.selected.insert(key);
            self.anchor = Some(key);
        }
    }

    fn toggle(&mut self, row: usize) {
        self.set_cursor(row);
        let key = self.rows[row].key;
        if !self.selected.remove(&key) {
            self.selected.insert(key);
        }
        self.anchor = Some(key);
    }

    /// Closes an item. What was selected inside it is no longer; the cursor
    /// moves to the item itself.
    fn collapse<S: TreeSource<Key = K>>(&mut self, source: &S, key: K) {
        self.set_expanded(key, false);
        let mut above = self.cursor.and_then(|cursor| source.parent(cursor));
        while let Some(parent) = above {
            if parent == key {
                let was_selected = self.cursor.is_some_and(|c| self.selected.contains(&c));
                self.cursor = Some(key);
                self.cursor_row = None;
                if was_selected {
                    self.selected.insert(key);
                }
                break;
            }
            above = source.parent(parent);
        }
    }

    /// The selected rows without those below another selected row.
    fn selected_tops(&self) -> Vec<usize> {
        let mut tops = Vec::new();
        let mut inside: Option<u32> = None;
        for (index, row) in self.rows.iter().enumerate() {
            if let Some(depth) = inside {
                if row.depth > depth {
                    continue;
                }
                inside = None;
            }
            if self.selected.contains(&row.key) {
                tops.push(index);
                inside = Some(row.depth);
            }
        }
        tops
    }

    fn row_parent(&self, row: usize) -> Option<usize> {
        let depth = self.rows[row].depth;
        if depth == 0 {
            return None;
        }
        // Walking back over the siblings can take long in a very wide item, but
        // happens only when the person moves something.
        (0..row).rev().find(|&above| self.rows[above].depth < depth)
    }
}

/// What happened in the tree in this frame.
pub struct TreeOutput<K> {
    /// The tree itself. Give it to
    /// [`context_menu`](super::menu::context_menu) for a menu on right click.
    pub response: Response,
    pub selection_changed: bool,
    /// Something to change in the source.
    pub change: Option<TreeChange<K>>,
    /// Goes with `change`, which is over as soon as it is made.
    pub edit: Edit,
    /// Enter was pressed on this item, or it was double clicked.
    pub activated: Option<K>,
    /// A drag of these items began, in the order they show. Call
    /// [`drag::carry`] to let other controls and 3D views take them, too.
    pub drag_started: Option<Vec<K>>,
    /// Something from another control was dropped here. See [`Tree::accept`].
    pub dropped: Option<Dropped<K>>,
}

/// Where something from another control was dropped.
#[derive(Clone, Debug)]
pub struct Dropped<K> {
    pub carried: Carried,
    /// `None` is the top level.
    pub parent: Option<K>,
    /// In front of this child, or at the end.
    pub before: Option<K>,
}

/// Whether something may be put under this item.
type Accept<'a, K> = &'a dyn Fn(&Carried, Option<K>) -> bool;

/// Drawn at the right end of a row, such as a button to hide the object.
type Tail<'a, K> = &'a mut dyn FnMut(&mut Ui, K);

/// Shows a [`TreeSource`].
#[must_use = "show it with .show(ui, state, source)"]
pub struct Tree<'a, K> {
    name: &'a str,
    height: Option<f32>,
    tail: Option<(f32, Tail<'a, K>)>,
    empty: &'a str,
    double_click_renames: bool,
    accept: Option<Accept<'a, K>>,
}

const ROW: f32 = size::CONTROL;
const LEFT: f32 = space::S;
/// How long a drag rests on a closed item before it opens.
const OPEN_AFTER: f64 = 0.6;

impl<'a, K: Copy + Eq + Hash + Debug + Send + Sync + 'static> Tree<'a, K> {
    pub fn new(name: &'a str) -> Self {
        Self {
            name,
            height: None,
            tail: None,
            empty: "Nothing here yet",
            double_click_renames: true,
            accept: None,
        }
    }

    /// Takes things that are dragged here from other controls. `accept` says
    /// whether they may go under an item, or to the top level.
    pub fn accept(mut self, accept: Accept<'a, K>) -> Self {
        self.accept = Some(accept);
        self
    }

    /// Defaults to all the space there is.
    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }

    /// Adds controls at the right end of every row.
    pub fn tail(mut self, width: f32, add: Tail<'a, K>) -> Self {
        self.tail = Some((width, add));
        self
    }

    /// Shown instead of rows when there are none.
    pub fn empty_text(mut self, text: &'a str) -> Self {
        self.empty = text;
        self
    }

    /// Makes a double click open the item, as Enter does, instead of renaming.
    pub fn double_click_opens(mut self) -> Self {
        self.double_click_renames = false;
        self
    }

    pub fn show<S: TreeSource<Key = K>>(
        mut self,
        ui: &mut Ui,
        state: &mut TreeState<K>,
        source: &S,
    ) -> TreeOutput<K> {
        let id = ui.make_persistent_id(self.name);
        let height = self.height.unwrap_or_else(|| ui.available_height());
        let (_, outer) = ui.allocate_space(vec2(ui.available_width(), height));
        state.rebuild(source);

        let mut act = Act::default();
        let focused = ui.memory(|memory| memory.has_focus(id));
        if focused && ui.is_enabled() {
            // One page is known from the last frame's size well enough.
            let page = ((outer.height() / ROW) as usize).saturating_sub(1).max(1);
            keyboard(ui, state, source, page, &mut act);
        }
        let response = ui.interact(outer, id, Sense::click_and_drag());
        if focused {
            let busy = state.drag.is_some() || state.pulling.is_some();
            keep_keys(ui, id, true, true, busy);
        }
        let enabled = ui.is_enabled();
        response.widget_info(|| WidgetInfo::labeled(Role::Tree, enabled, self.name));
        ui.ctx()
            .accesskit_node_builder(id, |node| node.set_multiselectable());

        // Opening and closing changed the rows. The rest of the frame has to
        // see them as they are now.
        state.rebuild(source);
        let cursor_row = state.find_cursor();
        if std::mem::take(&mut state.reveal)
            && let Some(row) = cursor_row
        {
            state.scroll.reveal(row);
        }

        let p = Palette::of(ui);
        ui.painter().rect_filled(outer, RADIUS, p.field);
        let area = outer.shrink(1.0);
        if state.rows.is_empty() {
            let galley = elided(
                ui.painter(),
                self.empty,
                body(),
                p.text_weak,
                area.width() - 16.0,
            );
            text_at(
                ui.painter(),
                area.left() + 8.0,
                area.top() + ROW / 2.0 + 2.0,
                galley,
            );
        }
        let mut scroll = state.scroll;
        if state.drag.is_some() || state.pulling.is_some() || state.guest.is_some() {
            scroll_at_edges(ui, area, ROW, &mut scroll);
        }
        let count = state.rows.len();
        // The scroll bar and controls in rows lie on top of the tree.
        let mut inner = ui.new_child(
            UiBuilder::new()
                .id_salt((id, "rows"))
                .max_rect(area)
                .accessibility_parent(id),
        );
        show_rows(
            &mut inner,
            id.with("scroll"),
            area,
            &mut scroll,
            count,
            ROW,
            |ui, rows| {
                pointer(
                    ui,
                    &response,
                    rows,
                    state,
                    source,
                    self.double_click_renames,
                    &mut act,
                );
                if let Some(accept) = self.accept {
                    guest(ui, &response, rows, state, source, accept, &mut act);
                }
                state.rebuild(source);
                self.paint(ui, id, rows, focused, state, source, &mut act);
            },
        );
        state.scroll = scroll;

        if state.renaming.is_some() && !act.rename_shown {
            // Its row was scrolled away or is gone. What was typed counts.
            finish_rename(state, source, true, &mut act);
        }
        if let Some(cursor) = act.cursor_node {
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_active_descendant(cursor.accesskit_id());
            });
        }
        if act.take_focus {
            response.request_focus();
        }

        ui.painter().rect_stroke(
            outer,
            RADIUS,
            Stroke::new(1.0, p.border),
            StrokeKind::Inside,
        );
        if focused {
            focus_ring(ui, outer);
        }
        TreeOutput {
            response,
            selection_changed: act.selection_changed,
            edit: Edit::instant_if(act.change.is_some()),
            change: act.change,
            activated: act.activated,
            drag_started: act.drag_started,
            dropped: act.dropped,
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn paint<S: TreeSource<Key = K>>(
        &mut self,
        ui: &mut Ui,
        id: Id,
        rows: &Rows,
        focused: bool,
        state: &mut TreeState<K>,
        source: &S,
        act: &mut Act<K>,
    ) {
        let p = Palette::of(ui);
        let hovered = ui
            .input(|input| input.pointer.hover_pos())
            .filter(|&pos| ui.rect_contains_pointer(rows.view) && rows.view.contains(pos))
            .and_then(|pos| rows.at(pos.y));
        let cursor_row = state.find_cursor();
        let dragged: HashSet<K> = state
            .drag
            .iter()
            .flat_map(|drag| drag.keys.iter().copied())
            .collect();
        for index in rows.visible.clone() {
            let Some(row) = state.rows.get(index).copied() else {
                break;
            };
            let rect = rows.rect(index);
            let row_id = id.with(("row", row.key));
            let selected = state.selected.contains(&row.key);
            let open = row.has_children && state.expanded.contains(&row.key);
            let label = source.label(row.key);
            let mut row_ui = ui.new_child(
                UiBuilder::new()
                    .scope_id(row_id)
                    .max_rect(rect)
                    .accessibility_role(Role::TreeItem),
            );
            describe(row_ui.ctx(), row_id, rect, |node| {
                node.set_label(label.as_ref());
                node.set_level(row.depth as usize);
                node.set_position_in_set(row.index as usize);
                node.set_size_of_set(row.siblings as usize);
                node.set_selected(selected);
                node.add_action(Action::Click);
                if row.has_children {
                    node.set_expanded(open);
                    node.add_action(if open {
                        Action::Collapse
                    } else {
                        Action::Expand
                    });
                }
            });
            requests(ui, row_id, index, state, source, act);
            if cursor_row == Some(index) {
                act.cursor_node = Some(row_id);
            }

            let painter = row_ui.painter().clone();
            let ink = if selected {
                let fill = if focused {
                    p.selection
                } else {
                    p.selection_idle
                };
                painter.rect_filled(rect, 0.0, fill);
                if focused { p.on_selection } else { p.text }
            } else {
                if hovered == Some(index) && state.drag.is_none() {
                    painter.rect_filled(rect, 0.0, p.row_hover);
                }
                p.text
            };
            let ink = if !ui.is_enabled() {
                p.text_disabled
            } else if dragged.contains(&row.key) {
                ink.gamma_multiply(0.5)
            } else {
                ink
            };
            if focused && cursor_row == Some(index) {
                painter.rect_stroke(rect, 0.0, Stroke::new(1.0, p.focus), StrokeKind::Inside);
            }

            let mut x = arrow_left(rect, row.depth);
            let middle = rect.center().y;
            let square = |x: f32| {
                Rect::from_min_size(
                    pos2(x, middle - size::ICON / 2.0),
                    egui::Vec2::splat(size::ICON),
                )
            };
            let weak = if selected && focused {
                p.on_selection
            } else {
                p.text_weak
            };
            if row.has_children {
                let arrow = if open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                };
                arrow.paint(&painter, square(x).shrink(2.0), weak);
            }
            x += size::ICON;
            if let Some(icon) = source.icon(row.key) {
                icon.paint(&painter, square(x), weak);
                x += size::ICON + space::S;
            } else {
                x += space::XS;
            }
            let tail = self.tail.as_ref().map_or(0.0, |(width, _)| *width);
            let right = rect.right() - tail - space::S;

            let renaming = state
                .renaming
                .as_mut()
                .filter(|renaming| renaming.key == row.key);
            if let Some(renaming) = renaming {
                act.rename_shown = true;
                let field =
                    Rect::from_min_max(pos2(x - 6.0, rect.top()), pos2(right, rect.bottom()));
                let field_id = id.with("rename");
                let mut child = row_ui.new_child(UiBuilder::new().max_rect(field));
                // The click that opened the field would take the keyboard away
                // from it again, so it waits for the next frame.
                let clicked = child.input(|input| input.pointer.any_click());
                if clicked && !renaming.started {
                    child.request_repaint();
                } else if !renaming.started {
                    renaming.started = true;
                    select_all(&child, field_id, &renaming.text);
                    child.memory_mut(|memory| memory.request_focus(field_id));
                }
                let outcome = TextField::new("Name")
                    .id(field_id)
                    .show(&mut child, &mut renaming.text);
                if outcome.response.lost_focus() {
                    let keep = !outcome.edit.cancelled;
                    // After Enter and Escape the keyboard goes back to the tree.
                    if child.input(|input| {
                        input.key_pressed(Key::Enter) || input.key_pressed(Key::Escape)
                    }) {
                        act.take_focus = true;
                    }
                    finish_rename(state, source, keep, act);
                }
            } else {
                let galley = elided(&painter, label.as_ref(), body(), ink, right - x);
                text_at(&painter, x, middle, galley);
            }
            if let Some((width, add)) = &mut self.tail {
                let tail = rect.with_min_x(rect.right() - *width);
                let mut child = row_ui.new_child(
                    UiBuilder::new()
                        .max_rect(tail)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                child.spacing_mut().item_spacing.x = 0.0;
                add(&mut child, row.key);
            }
        }
        if let Some(pulling) = &state.pulling
            && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
        {
            pulling.band.paint(ui, rows, rows.view.left(), pos);
        }
        let own = state.drag.as_ref().and_then(|drag| drag.target);
        let foreign = state.guest.and_then(|guest| guest.target);
        if let Some(target) = own.or(foreign) {
            let painter = ui.painter();
            match target.line {
                Some((row, depth)) => {
                    let y = if row < rows.visible.end.max(1) || row == 0 {
                        rows.rect(row).top()
                    } else {
                        rows.rect(row - 1).bottom()
                    };
                    let y = y.clamp(rows.view.top() + 1.0, rows.view.bottom() - 1.0);
                    let x = arrow_left(rows.view, depth) + size::ICON / 2.0;
                    painter.hline(x + 3.0..=rows.view.right(), y, Stroke::new(2.0, p.accent));
                    painter.circle_stroke(pos2(x, y), 3.0, Stroke::new(2.0, p.accent));
                }
                None => {
                    painter.rect_stroke(
                        rows.rect(target.row),
                        RADIUS,
                        Stroke::new(2.0, p.accent),
                        StrokeKind::Inside,
                    );
                }
            }
        }
    }
}

struct Act<K> {
    selection_changed: bool,
    change: Option<TreeChange<K>>,
    activated: Option<K>,
    cursor_node: Option<Id>,
    rename_shown: bool,
    take_focus: bool,
    drag_started: Option<Vec<K>>,
    dropped: Option<Dropped<K>>,
}

impl<K> Default for Act<K> {
    fn default() -> Self {
        Self {
            selection_changed: false,
            change: None,
            activated: None,
            cursor_node: None,
            rename_shown: false,
            take_focus: false,
            drag_started: None,
            dropped: None,
        }
    }
}

fn arrow_left(rect: Rect, depth: u32) -> f32 {
    rect.left() + LEFT + depth as f32 * size::INDENT
}

fn finish_rename<S: TreeSource>(
    state: &mut TreeState<S::Key>,
    source: &S,
    keep: bool,
    act: &mut Act<S::Key>,
) {
    let Some(renaming) = state.renaming.take() else {
        return;
    };
    let name = renaming.text.trim();
    if keep
        && !name.is_empty()
        && source.contains(renaming.key)
        && name != source.name(renaming.key)
    {
        act.change = Some(TreeChange::Rename {
            key: renaming.key,
            name: name.to_owned(),
        });
    }
}

/// What a screen reader asked a row to do.
fn requests<S: TreeSource>(
    ui: &Ui,
    row_id: Id,
    row: usize,
    state: &mut TreeState<S::Key>,
    source: &S,
    act: &mut Act<S::Key>,
) {
    let asked = |action| ui.input(|input| input.has_accesskit_action_request(row_id, action));
    let key = state.rows[row].key;
    if asked(Action::Click) {
        state.move_to(row, Modifiers::NONE);
        act.selection_changed = true;
        act.take_focus = true;
    }
    if asked(Action::Expand) {
        state.set_expanded(key, true);
        ui.request_repaint();
    }
    if asked(Action::Collapse) {
        state.collapse(source, key);
        ui.request_repaint();
    }
}

fn keyboard<S: TreeSource>(
    ui: &Ui,
    state: &mut TreeState<S::Key>,
    source: &S,
    page: usize,
    act: &mut Act<S::Key>,
) {
    let ctx = ui.ctx();
    if state.drag.is_some() {
        if take_key(ctx, Modifiers::NONE, Key::Escape) > 0 {
            state.drag = None;
            state.pressed = None;
        }
        return;
    }
    if state.pulling.is_some() {
        if take_key(ctx, Modifiers::NONE, Key::Escape) > 0
            && let Some(pulling) = state.pulling.take()
        {
            state.selected = pulling.before;
            act.selection_changed = true;
        }
        return;
    }
    let Some(last) = state.rows.len().checked_sub(1) else {
        return;
    };
    if drag::picks_up(ctx) && !state.selected.is_empty() {
        act.drag_started = Some(state.selected().collect());
    }
    for modifiers in [
        Modifiers::NONE,
        Modifiers::SHIFT,
        Modifiers::COMMAND,
        Modifiers::COMMAND | Modifiers::SHIFT,
    ] {
        let mut go =
            |key: Key, state: &mut TreeState<S::Key>, to: &dyn Fn(usize, usize) -> usize| {
                let times = take_key(ctx, modifiers, key);
                if times == 0 {
                    return;
                }
                let row = match state.find_cursor() {
                    Some(row) => to(row, times),
                    None if key == Key::End => last,
                    None => 0,
                };
                state.move_to(row.min(last), modifiers);
                act.selection_changed |= modifiers != Modifiers::COMMAND;
            };
        go(Key::ArrowDown, state, &|row, n| row + n);
        go(Key::ArrowUp, state, &|row, n| row.saturating_sub(n));
        go(Key::PageDown, state, &|row, n| row + n * page);
        go(Key::PageUp, state, &|row, n| row.saturating_sub(n * page));
        go(Key::Home, state, &|_, _| 0);
        go(Key::End, state, &|_, _| last);
    }

    if take_key(ctx, Modifiers::COMMAND, Key::A) > 0 {
        state.selected = state.rows.iter().map(|row| row.key).collect();
        act.selection_changed = true;
    }
    if let Some(row) = state.find_cursor() {
        let current = state.rows[row];
        for _ in 0..take_key(ctx, Modifiers::NONE, Key::ArrowRight).min(1) {
            if current.has_children && !state.is_expanded(current.key) {
                state.set_expanded(current.key, true);
            } else if current.has_children && row < last {
                state.move_to(row + 1, Modifiers::NONE);
                act.selection_changed = true;
            }
        }
        for _ in 0..take_key(ctx, Modifiers::NONE, Key::ArrowLeft).min(1) {
            if current.has_children && state.is_expanded(current.key) {
                state.collapse(source, current.key);
            } else if let Some(parent) = state.row_parent(row) {
                state.move_to(parent, Modifiers::NONE);
                act.selection_changed = true;
            }
        }
        // Space is also a letter while a name is being typed.
        if !state.typed.is_active(ctx) && take_key(ctx, Modifiers::NONE, Key::Space) > 0 {
            state.move_to(row, Modifiers::NONE);
            act.selection_changed = true;
        }
        if take_key(ctx, Modifiers::COMMAND, Key::Space) > 0 {
            state.toggle(row);
            act.selection_changed = true;
        }
        if take_key(ctx, Modifiers::NONE, Key::Enter) > 0 {
            act.activated = Some(current.key);
        }
        if take_key(ctx, Modifiers::NONE, Key::F2) > 0 && source.can_rename(current.key) {
            state.rename(source, current.key);
        }
        if take_key(ctx, Modifiers::NONE, Key::Delete) > 0 {
            let keys: Vec<_> = state
                .selected_tops()
                .into_iter()
                .map(|row| state.rows[row].key)
                .collect();
            if !keys.is_empty() && keys.iter().all(|&key| source.can_delete(key)) {
                // The keyboard stays where it was, on what comes next.
                let next = state.rows[row..]
                    .iter()
                    .chain(state.rows[..row].iter().rev())
                    .find(|row| {
                        let mut above = Some(row.key);
                        while let Some(key) = above {
                            if state.selected.contains(&key) {
                                return false;
                            }
                            above = source.parent(key);
                        }
                        true
                    })
                    .map(|row| row.key);
                state.selected.clear();
                state.cursor_row = None;
                state.cursor = next;
                if let Some(next) = next {
                    state.selected.insert(next);
                    state.anchor = Some(next);
                }
                act.selection_changed = true;
                act.change = Some(TreeChange::Delete { keys });
            }
        }
        for (key, step) in [
            (Key::ArrowUp, Step::Up),
            (Key::ArrowDown, Step::Down),
            (Key::ArrowLeft, Step::Out),
            (Key::ArrowRight, Step::In),
        ] {
            if take_key(ctx, Modifiers::ALT, key) > 0 {
                act.change = act
                    .change
                    .take()
                    .or_else(|| keyboard_move(state, source, step));
            }
        }
    }
    let rows = &state.rows;
    let from = state.cursor_row.unwrap_or(last);
    if let Some(row) = state.typed.find(ctx, from, rows.len(), |row, typed| {
        starts_with(&source.label(rows[row].key), typed)
    }) {
        state.move_to(row, Modifiers::NONE);
        act.selection_changed = true;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Up,
    Down,
    Out,
    In,
}

/// Alt with an arrow key. Works on items that share a parent.
fn keyboard_move<S: TreeSource>(
    state: &mut TreeState<S::Key>,
    source: &S,
    step: Step,
) -> Option<TreeChange<S::Key>> {
    let keys: Vec<_> = state
        .selected_tops()
        .into_iter()
        .map(|row| state.rows[row].key)
        .collect();
    let parent = source.parent(*keys.first()?);
    if keys.iter().any(|&key| source.parent(key) != parent) {
        return None;
    }
    let mut siblings = Vec::new();
    source.children(parent, &mut siblings);
    let first = siblings.iter().position(|key| *key == keys[0])?;
    let last = siblings.iter().position(|key| Some(key) == keys.last())?;
    let (parent, before) = match step {
        Step::Up => (parent, Some(*siblings.get(first.checked_sub(1)?)?)),
        Step::Down => {
            siblings.get(last + 1)?;
            (parent, siblings.get(last + 2).copied())
        }
        Step::Out => {
            let out_of = parent?;
            let above = source.parent(out_of);
            let mut around = Vec::new();
            source.children(above, &mut around);
            let at = around.iter().position(|key| *key == out_of)?;
            (above, around.get(at + 1).copied())
        }
        Step::In => (Some(*siblings.get(first.checked_sub(1)?)?), None),
    };
    let change = plan_move(source, keys, parent, before)?;
    if let Some(parent) = parent {
        state.set_expanded(parent, true);
    }
    state.reveal = true;
    Some(change)
}

/// Checks a move. Returns `None` if it is not allowed or changes nothing.
fn plan_move<S: TreeSource>(
    source: &S,
    keys: Vec<S::Key>,
    parent: Option<S::Key>,
    before: Option<S::Key>,
) -> Option<TreeChange<S::Key>> {
    let moved: HashSet<S::Key> = keys.iter().copied().collect();
    let mut above = parent;
    while let Some(key) = above {
        if moved.contains(&key) {
            return None; // into itself
        }
        above = source.parent(key);
    }
    if !keys.iter().all(|&key| source.can_move(key)) || !source.accepts(parent, &keys) {
        return None;
    }
    let mut siblings = Vec::new();
    source.children(parent, &mut siblings);
    let at = before
        .and_then(|before| siblings.iter().position(|key| *key == before))
        .unwrap_or(siblings.len());
    let before = siblings[at..]
        .iter()
        .copied()
        .find(|key| !moved.contains(key));
    if keys.iter().all(|&key| source.parent(key) == parent) {
        let mut after: Vec<_> = siblings
            .iter()
            .copied()
            .filter(|key| !moved.contains(key))
            .collect();
        let at = before
            .and_then(|before| after.iter().position(|key| *key == before))
            .unwrap_or(after.len());
        after.splice(at..at, keys.iter().copied());
        if after == siblings {
            return None;
        }
    }
    Some(TreeChange::Move {
        keys,
        parent,
        before,
    })
}

fn pointer<S: TreeSource>(
    ui: &Ui,
    response: &Response,
    rows: &Rows,
    state: &mut TreeState<S::Key>,
    source: &S,
    double_click_renames: bool,
    act: &mut Act<S::Key>,
) {
    let Some(pos) = ui.input(|input| input.pointer.interact_pos()) else {
        return;
    };
    let modifiers = ui.input(|input| input.modifiers);
    let (primary, secondary) = ui.input(|input| {
        (
            input.pointer.button_pressed(PointerButton::Primary),
            input.pointer.button_pressed(PointerButton::Secondary),
        )
    });
    let on_tree = response.contains_pointer() && rows.view.contains(pos);
    let row = rows.at(pos.y).filter(|_| on_tree);
    let on_arrow = |row: usize, state: &TreeState<S::Key>| {
        let flat = &state.rows[row];
        let left = arrow_left(rows.view, flat.depth);
        flat.has_children && (left - 2.0..left + size::ICON).contains(&pos.x)
    };

    if (primary || secondary) && on_tree {
        response.request_focus();
        state.pressed = None;
        state.pulling = None;
        match row {
            Some(row) if primary && on_arrow(row, state) => {
                let key = state.rows[row].key;
                if state.is_expanded(key) {
                    state.collapse(source, key);
                } else if modifiers.shift {
                    state.expand_all(source, key);
                } else {
                    state.set_expanded(key, true);
                }
                return;
            }
            Some(row) => {
                let key = state.rows[row].key;
                let selected = state.selected.contains(&key);
                if secondary {
                    if !selected {
                        state.move_to(row, Modifiers::NONE);
                    }
                    state.set_cursor(row);
                } else if modifiers.shift {
                    state.move_to(row, modifiers);
                } else if modifiers.command {
                    state.toggle(row);
                    state.pressed = Some((key, false));
                } else {
                    // A press on one of several selected rows may start a drag
                    // of all of them, so the others stay for now.
                    state.pressed = Some((key, selected && state.selected.len() > 1));
                    if selected {
                        state.set_cursor(row);
                        state.anchor = Some(key);
                    } else {
                        state.move_to(row, Modifiers::NONE);
                    }
                }
                act.selection_changed = true;
            }
            None => {
                if primary {
                    let before = state.selected.clone();
                    let add = modifiers.command || modifiers.shift;
                    if !modifiers.any() && !state.selected.is_empty() {
                        state.selected.clear();
                        act.selection_changed = true;
                    }
                    state.pulling = Some(Pulling {
                        band: Band::new(rows, rows.view.left(), pos),
                        before,
                        add,
                        rows: 0..0,
                    });
                }
            }
        }
        // The row is under the pointer, so it needs no scrolling.
        state.reveal = false;
    }

    if response.clicked()
        && let Some((key, true)) = state.pressed
        && let Some(row) = state.row_of(key)
    {
        state.move_to(row, Modifiers::NONE);
        act.selection_changed = true;
    }
    if response.double_clicked()
        && !modifiers.any()
        && let Some(row) = row
        && !on_arrow(row, state)
    {
        let key = state.rows[row].key;
        if double_click_renames && source.can_rename(key) {
            state.rename(source, key);
        } else {
            act.activated = Some(key);
        }
    }

    if response.drag_started_by(PointerButton::Primary)
        && let Some((key, _)) = state.pressed
        && state.selected.contains(&key)
    {
        let keys: Vec<_> = state
            .selected_tops()
            .into_iter()
            .map(|row| state.rows[row].key)
            .collect();
        let movable = keys.iter().all(|&key| source.can_move(key));
        act.drag_started = Some(state.selected().collect());
        state.drag = Some(Drag {
            keys,
            target: None,
            hovering: None,
            movable,
        });
    }
    pull(response, rows, pos, state, act);
    if let Some(mut drag) = state.drag.take() {
        if response.dragged() {
            let keys: HashSet<_> = drag.keys.iter().copied().collect();
            let allowed = |parent: Option<S::Key>| {
                let mut above = parent;
                while let Some(key) = above {
                    if keys.contains(&key) {
                        return false; // into itself
                    }
                    above = source.parent(key);
                }
                drag.movable && source.accepts(parent, &drag.keys)
            };
            drag.target = drop_target(ui, rows, pos, state, source, &mut drag.hovering, &allowed);
            // Another control might take what this one does not.
            if !drag::stays_inside(ui.ctx(), drag.target.is_some()) {
                ui.set_cursor_icon(if drag.target.is_some() {
                    CursorIcon::Grabbing
                } else {
                    CursorIcon::NoDrop
                });
            }
            state.drag = Some(drag);
        } else if response.drag_stopped()
            && let Some(target) = drag.target
            && let Some(change) = plan_move(source, drag.keys, target.parent, target.before)
        {
            if let Some(parent) = target.parent {
                state.set_expanded(parent, true);
            }
            act.change = Some(change);
        }
    }
}

/// Selects what the rectangle covers.
fn pull<K: Copy + Eq + Hash>(
    response: &Response,
    rows: &Rows,
    pos: egui::Pos2,
    state: &mut TreeState<K>,
    act: &mut Act<K>,
) {
    let Some(mut pulling) = state.pulling.take() else {
        return;
    };
    if !response.dragged() {
        // Not yet, or not any more.
        if response.is_pointer_button_down_on() {
            state.pulling = Some(pulling);
        }
        return;
    }
    let now = pulling.band.rows(rows, pos);
    let was = std::mem::replace(&mut pulling.rows, now.clone());
    if now != was {
        // Only what came or went, so a long list stays fast.
        for row in was.clone().filter(|row| !now.contains(row)) {
            let key = state.rows.get(row).map(|row| row.key);
            if let Some(key) = key.filter(|key| !pulling.add || !pulling.before.contains(key)) {
                state.selected.remove(&key);
            }
        }
        for row in now.clone().filter(|row| !was.contains(row)) {
            state.selected.insert(state.rows[row].key);
        }
        // The keyboard goes on from the far end.
        let up = pulling.band.starts_below(rows, pos);
        let ends = if up {
            (now.start, now.end.saturating_sub(1))
        } else {
            (now.end.saturating_sub(1), now.start)
        };
        if !now.is_empty() {
            state.set_cursor(ends.0);
            state.anchor = Some(state.rows[ends.1].key);
            state.reveal = false;
        }
        act.selection_changed = true;
    }
    state.pulling = Some(pulling);
}

/// Takes what is dragged here from another control.
fn guest<S: TreeSource>(
    ui: &Ui,
    response: &Response,
    rows: &Rows,
    state: &mut TreeState<S::Key>,
    source: &S,
    accept: Accept<'_, S::Key>,
    act: &mut Act<S::Key>,
) {
    let before = state.guest.take();
    let Some(carried) = drag::carried(ui.ctx()).filter(|carried| carried.from != response.id)
    else {
        return;
    };
    let allowed = |parent: Option<S::Key>| accept(&carried, parent);
    let mut hovering = before.and_then(|guest| guest.hovering);
    let mut target = None;
    let over = drag::quietly_over(ui, response, |_| {
        target = if let Some(pos) = drag::pointer(ui) {
            drop_target(ui, rows, pos, state, source, &mut hovering, &allowed)
        } else {
            // With the keyboard: into the current item, or below it.
            state.find_cursor().and_then(|row| {
                let key = state.rows[row].key;
                let inside = Target {
                    parent: Some(key),
                    before: None,
                    line: None,
                    row,
                };
                if allowed(Some(key)) {
                    return Some(inside);
                }
                let parent = source.parent(key);
                let mut siblings = Vec::new();
                source.children(parent, &mut siblings);
                let at = siblings.iter().position(|sibling| *sibling == key)?;
                allowed(parent).then_some(Target {
                    parent,
                    before: siblings.get(at + 1).copied(),
                    line: Some((row + 1, state.rows[row].depth)),
                    row,
                })
            })
        };
        if target.is_none() && state.rows.is_empty() && allowed(None) {
            target = Some(Target {
                parent: None,
                before: None,
                line: Some((0, 0)),
                row: 0,
            });
        }
        target.is_some()
    });
    match (over, target) {
        (Some(over), Some(target)) if over.dropped => {
            if let Some(parent) = target.parent {
                state.set_expanded(parent, true);
            }
            act.dropped = Some(Dropped {
                carried: over.carried,
                parent: target.parent,
                before: target.before,
            });
        }
        _ => state.guest = Some(Guest { target, hovering }),
    }
}

/// Finds out where the items would go, and opens closed items the pointer
/// rests on.
fn drop_target<S: TreeSource>(
    ui: &Ui,
    rows: &Rows,
    pos: egui::Pos2,
    state: &mut TreeState<S::Key>,
    source: &S,
    hovering: &mut Option<(S::Key, f64)>,
    allowed: &dyn Fn(Option<S::Key>) -> bool,
) -> Option<Target<S::Key>> {
    let area = rows.view.expand2(vec2(40.0, 24.0));
    if !area.contains(pos) || state.rows.is_empty() {
        *hovering = None;
        return None;
    }
    let y = pos.y.clamp(rows.view.top(), rows.view.bottom() - 0.5);
    let count = state.rows.len();
    let allowed = |target: Target<S::Key>| allowed(target.parent).then_some(target);

    // The gap the line would be in: above row `gap`.
    let gap = match rows.at(y) {
        None => count,
        Some(row) => {
            let flat = state.rows[row];
            let rect = rows.rect(row);
            let along = (y - rect.top()) / rect.height();
            let inside = allowed(Target {
                parent: Some(flat.key),
                before: None,
                line: None,
                row,
            });
            // With room for all three, the middle half puts items inside.
            let edge = if inside.is_some() { 0.25 } else { 0.5 };
            if along < edge {
                *hovering = None;
                row
            } else if along >= 1.0 - edge {
                *hovering = None;
                row + 1
            } else {
                let now = ui.input(|input| input.time);
                if flat.has_children && !state.is_expanded(flat.key) {
                    match *hovering {
                        Some((key, since)) if key == flat.key => {
                            if now - since >= OPEN_AFTER {
                                state.set_expanded(flat.key, true);
                            }
                        }
                        _ => *hovering = Some((flat.key, now)),
                    }
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(100));
                }
                return inside;
            }
        }
    };

    // Between two rows there can be several levels: after the last child of an
    // item, or after the item itself. The pointer picks one from left to right.
    let below = state.rows.get(gap).map_or(0, |row| row.depth);
    let above = gap.checked_sub(1).map_or(0, |row| state.rows[row].depth);
    let wanted = ((pos.x - rows.view.left() - LEFT) / size::INDENT).max(0.0) as u32;
    let depth = wanted.clamp(below, above.max(below));
    let (parent, before) = if gap < count && depth == below {
        let key = state.rows[gap].key;
        (source.parent(key), Some(key))
    } else {
        // Behind the item of this depth that ends here.
        let mut row = state.rows[gap - 1].key;
        for _ in depth..above {
            row = source.parent(row)?;
        }
        let parent = source.parent(row);
        let mut siblings = Vec::new();
        source.children(parent, &mut siblings);
        let at = siblings.iter().position(|key| *key == row)?;
        (parent, siblings.get(at + 1).copied())
    };
    allowed(Target {
        parent,
        before,
        line: Some((gap, depth)),
        row: gap.min(count - 1),
    })
}

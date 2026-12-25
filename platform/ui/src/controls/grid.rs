//! A grid of pictures that stays fast with hundreds of thousands of items, for
//! assets and other things people know by how they look.
//!
//! The items belong to the application, which describes them through
//! [`GridSource`]. The grid only asks for what shows. It says in
//! [`GridOutput::wanted`] which pictures it needs next, so the application can
//! load or draw them in the background and hand out textures as they become
//! ready.
//!
//! | Key | |
//! |---|---|
//! | arrows, Page Up, Page Down, Home, End | move; with Shift extend the selection, with Ctrl leave it |
//! | Space, Ctrl+Space | select this item, add or remove it |
//! | Ctrl+A | select all items |
//! | Enter | open the item |
//! | F2 | rename in place, where [`GridSource::can_rename`] allows it |
//! | Ctrl+Shift+D | pick the selected items up, to drop them on another control |
//! | letters | go to the next item that starts with them |
//!
//! Ctrl and the wheel change the size of the pictures, and so does
//! [`GridState::size_slider`], which the keyboard reaches. Dragging from the
//! space between the pictures selects with a rectangle.
//!
//! While a name is typed, Enter and a click elsewhere keep it and Escape brings
//! the old one back.

use std::borrow::Cow;
use std::ops::Range;

use egui::accesskit::{Action, Role};
use egui::emath::GuiRounding as _;
use egui::{
    Color32, Id, Key, Modifiers, PointerButton, Pos2, Rect, Response, Sense, Stroke, StrokeKind,
    TextureId, Ui, UiBuilder, Vec2, WidgetInfo, pos2, vec2,
};

use super::band::Band;
use super::drag::Carried;
use super::number::NumberSpec;
use super::scroll::{RowScroll, Rows, scroll_at_edges, show_rows};
use super::slider::slider;
use super::table::RowSet;
use super::text::{TextField, select_first};
use super::{
    Outcome, TypeAhead, describe, drag, elided, focus_ring, keep_keys, starts_with, take_key,
    text_at,
};
use crate::Icon;
use crate::theme::{Palette, RADIUS, body, size, space};

/// What there is to show of an item.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Picture {
    /// A texture and its size, which gives the shape.
    Ready(TextureId, Vec2),
    /// It is being made. The icon shows until then. Ask for a new frame when it
    /// is ready.
    #[default]
    Loading,
    /// There is none, so the icon stays.
    None,
}

/// The items of a grid.
pub trait GridSource {
    fn count(&self) -> usize;
    fn label(&self, item: usize) -> Cow<'_, str>;
    fn picture(&self, item: usize) -> Picture;
    fn icon(&self, _item: usize) -> Icon {
        Icon::File
    }
    fn can_rename(&self, _item: usize) -> bool {
        false
    }
    /// How many characters at the start of the name are selected when renaming
    /// begins, such as those in front of the ending of a file. Defaults to all.
    fn rename_part(&self, item: usize) -> usize {
        self.label(item).chars().count()
    }
    /// Says what is wrong with a new name. It shows at the field, and Enter
    /// does not take the name.
    fn check_name(&self, _item: usize, _name: &str) -> Result<(), String> {
        Ok(())
    }
}

/// The smallest and largest pictures, in points.
pub const SIZES: std::ops::RangeInclusive<f32> = 32.0..=256.0;
/// Around the picture and the name.
const PAD: f32 = 6.0;
const NAME: f32 = 20.0;

/// Items being selected with a rectangle.
#[derive(Clone, Debug)]
struct Pulling {
    band: Band,
    /// What stays selected.
    base: RowSet,
    /// What was selected before.
    before: RowSet,
    under_way: bool,
}

/// A name being typed.
#[derive(Clone, Debug)]
struct Renaming {
    item: usize,
    text: String,
    started: bool,
}

/// How the person set the grid up. Belongs to the application; the size is
/// worth saving.
#[derive(Clone, Debug)]
pub struct GridState {
    /// Edge of the pictures in points.
    pub size: f32,
    pub selection: RowSet,
    pub scroll: RowScroll,
    count: usize,
    /// Items in one row, in the last frame.
    columns: usize,
    /// Height of a row in the last frame.
    height: f32,
    cursor: Option<usize>,
    anchor: Option<usize>,
    reveal: bool,
    /// Whether letting go of the button selects only this item.
    pressed: Option<usize>,
    grabbed: bool,
    pulling: Option<Pulling>,
    renaming: Option<Renaming>,
    typed: TypeAhead,
}

impl Default for GridState {
    fn default() -> Self {
        Self {
            size: 96.0,
            selection: RowSet::default(),
            scroll: RowScroll::default(),
            count: 0,
            columns: 1,
            height: 0.0,
            cursor: None,
            anchor: None,
            reveal: false,
            pressed: None,
            grabbed: false,
            pulling: None,
            renaming: None,
            typed: TypeAhead::default(),
        }
    }
}

impl GridState {
    /// Starts with pictures of this size.
    pub fn with_size(size: f32) -> Self {
        Self {
            size,
            ..Self::default()
        }
    }

    /// The item the keyboard is on.
    pub fn cursor(&self) -> Option<usize> {
        self.cursor
    }

    /// Selects one item and brings it into view.
    pub fn select(&mut self, item: usize) {
        self.selection.clear();
        self.selection.insert(item);
        self.anchor = Some(item);
        self.go_to(item);
    }

    /// Starts typing a new name for an item, as F2 does.
    pub fn rename<S: GridSource>(&mut self, source: &S, item: usize) {
        self.renaming = Some(Renaming {
            item,
            text: source.label(item).into_owned(),
            started: false,
        });
        self.go_to(item);
    }

    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    /// Call this after adding, removing or sorting items, so the selection
    /// stays on the same things. `new_place` says where an old item is now.
    pub fn items_moved(&mut self, new_place: impl Fn(usize) -> Option<usize>) {
        let mut selection = RowSet::default();
        for item in self.selection.iter().filter_map(&new_place) {
            selection.insert(item);
        }
        self.selection = selection;
        self.cursor = self.cursor.and_then(&new_place);
        self.anchor = self.cursor;
        self.renaming = self.renaming.take().and_then(|mut renaming| {
            renaming.item = new_place(renaming.item)?;
            Some(renaming)
        });
        self.pulling = None;
        self.count = usize::MAX;
    }

    /// A slider for the size of the pictures.
    pub fn size_slider(&mut self, ui: &mut Ui, name: &str, width: f32) -> Outcome {
        let spec = NumberSpec {
            min: f64::from(*SIZES.start()),
            max: f64::from(*SIZES.end()),
            ..NumberSpec::default()
        };
        let mut value = f64::from(self.size);
        let outcome = slider(ui, name, &mut value, &spec, width);
        self.size = value as f32;
        outcome
    }

    fn go_to(&mut self, item: usize) {
        self.cursor = Some(item);
        self.reveal = true;
    }

    /// Moves the cursor and selects as Shift and Ctrl say.
    fn move_to(&mut self, item: usize, modifiers: Modifiers) {
        self.go_to(item);
        if modifiers.shift {
            let anchor = self.anchor.unwrap_or(item);
            if !modifiers.command {
                self.selection.clear();
            }
            self.selection
                .insert_range(anchor.min(item)..anchor.max(item) + 1);
            self.anchor = Some(anchor);
        } else if !modifiers.command {
            self.selection.clear();
            self.selection.insert(item);
            self.anchor = Some(item);
        }
    }

    fn toggle(&mut self, item: usize) {
        if self.selection.contains(item) {
            self.selection.remove(item);
        } else {
            self.selection.insert(item);
        }
        self.go_to(item);
        self.anchor = Some(item);
    }
}

/// What happened in the grid in this frame.
pub struct GridOutput {
    pub response: Response,
    pub selection_changed: bool,
    /// The person changed the size of the pictures with Ctrl and the wheel.
    pub size_changed: bool,
    /// Enter or a double click on this item.
    pub activated: Option<usize>,
    /// A drag of these items began. Call [`drag::carry`] to let other controls
    /// and 3D views take them.
    pub drag_started: Option<Vec<usize>>,
    /// A new name for an item, for the application to put into its source. It
    /// is one undo step.
    pub renamed: Option<(usize, String)>,
    /// Something was dropped on this item. See [`Grid::accept`].
    pub dropped: Option<(Carried, usize)>,
    /// The item under the pointer.
    pub hovered: Option<usize>,
    /// The items that show at least in part.
    pub visible: Range<usize>,
    /// Items whose picture is still [`Picture::Loading`], the most urgent ones
    /// first: what shows, then a page below and a page above. Whatever is not
    /// in here any more needs no work.
    pub wanted: Vec<usize>,
}

/// Where the cells are.
#[derive(Clone, Copy)]
struct Cells {
    columns: usize,
    width: f32,
    height: f32,
}

impl Cells {
    fn new(width: f32, picture: f32) -> Self {
        let least = picture + 2.0 * PAD;
        let columns = ((width / least) as usize).max(1);
        Self {
            columns,
            width: (width / columns as f32).max(least.min(width)),
            height: picture + NAME + 2.0 * PAD,
        }
    }

    fn rect(self, rows: &Rows, item: usize) -> Rect {
        let row = rows.rect(item / self.columns);
        let left = row.left() + (item % self.columns) as f32 * self.width;
        Rect::from_x_y_ranges(left..=left + self.width, row.y_range())
    }

    /// The items a rectangle touches, by the inner part of their cells.
    fn within(self, rows: &Rows, band: &Band, pos: Pos2, count: usize) -> RowSet {
        let (top, bottom) = band.height(rows, pos);
        let (left, right) = band.width(rows.view.left(), pos);
        let mut set = RowSet::default();
        let touched = |column: &usize| {
            let start = *column as f32 * self.width;
            left <= start + self.width - PAD && right >= start + PAD
        };
        let columns = (0..self.columns).filter(touched);
        let columns = columns.clone().min().zip(columns.max());
        let Some((first, last)) = columns else {
            return set;
        };
        let height = f64::from(rows.height);
        for row in rows.between(top, bottom) {
            let start = row as f64 * height;
            let pad = f64::from(PAD);
            if top <= start + height - pad && bottom >= start + pad {
                let start = row * self.columns;
                set.insert_range((start + first).min(count)..(start + last + 1).min(count));
            }
        }
        set
    }
}

/// Whether something may be dropped on this item.
type Accept<'a> = &'a dyn Fn(&Carried, usize) -> bool;

/// Shows a [`GridSource`].
#[must_use = "show it with .show(ui, state, source)"]
pub struct Grid<'a> {
    name: &'a str,
    height: Option<f32>,
    empty: &'a str,
    drag_items: bool,
    accept: Option<Accept<'a>>,
}

impl<'a> Grid<'a> {
    pub fn new(name: &'a str) -> Self {
        Self {
            name,
            height: None,
            empty: "Nothing here yet",
            drag_items: false,
            accept: None,
        }
    }

    /// Defaults to all the space there is.
    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }

    pub fn empty_text(mut self, text: &'a str) -> Self {
        self.empty = text;
        self
    }

    /// Lets the person drag items out. See [`GridOutput::drag_started`].
    pub fn drag_items(mut self) -> Self {
        self.drag_items = true;
        self
    }

    /// Takes things that are dragged onto an item, from this grid or from
    /// another control, such as files onto a folder. `accept` says which item
    /// takes them. With the keyboard, that is the current item.
    pub fn accept(mut self, accept: Accept<'a>) -> Self {
        self.accept = Some(accept);
        self
    }

    pub fn show<S: GridSource>(self, ui: &mut Ui, state: &mut GridState, source: &S) -> GridOutput {
        let id = ui.make_persistent_id(self.name);
        let height = self.height.unwrap_or_else(|| ui.available_height());
        let (_, outer) = ui.allocate_space(vec2(ui.available_width(), height));
        let area = outer.shrink(1.0);
        let count = source.count();
        if count != state.count {
            if state.count != usize::MAX && count < state.count {
                // The numbers may now mean something else.
                state.selection.clear();
                state.cursor = None;
                state.anchor = None;
                state.renaming = None;
            }
            state.pulling = None;
            state.count = count;
        }

        let mut out = Happened::default();
        let focused = ui.memory(|memory| memory.has_focus(id));
        if focused && ui.is_enabled() {
            let page = ((area.height() / state.height.max(1.0)) as usize).max(1);
            keyboard(ui, state, source, page, &mut out);
        }
        let response = ui.interact(outer, id, Sense::click_and_drag());
        if focused {
            keep_keys(ui, id, true, true, state.pulling.is_some());
        }
        if response.contains_pointer() && ui.is_enabled() {
            let zoom = ui.input(egui::InputState::zoom_delta);
            if zoom != 1.0 {
                state.size *= zoom;
                out.size_changed = true;
            }
        }
        state.size = state.size.clamp(*SIZES.start(), *SIZES.end());
        let picture = state.size.round();

        // The bar takes some width, which can take a column.
        let mut cells = Cells::new(area.width(), picture);
        if count.div_ceil(cells.columns) as f64 * f64::from(cells.height) > f64::from(area.height())
        {
            cells = Cells::new(area.width() - size::SCROLLBAR, picture);
        }
        self.keep_place(state, cells, area.height());
        if std::mem::take(&mut state.reveal)
            && let Some(item) = state.cursor
        {
            state.scroll.reveal(item / cells.columns);
        }

        let enabled = ui.is_enabled();
        response.widget_info(|| WidgetInfo::labeled(Role::ListBox, enabled, self.name));
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_multiselectable();
            node.set_size_of_set(count);
        });
        let p = Palette::of(ui);
        ui.painter().rect_filled(outer, RADIUS, p.field);
        if count == 0 {
            let width = area.width() - 16.0;
            let galley = elided(ui.painter(), self.empty, body(), p.text_weak, width);
            let y = area.top() + size::CONTROL / 2.0 + 2.0;
            text_at(ui.painter(), area.left() + 8.0, y, galley);
        }
        let mut scroll = state.scroll;
        if state.pulling.as_ref().is_some_and(|it| it.under_way) {
            scroll_at_edges(ui, area, size::CONTROL, &mut scroll);
        }
        let mut inner = ui.new_child(
            UiBuilder::new()
                .id_salt((id, "items"))
                .max_rect(area)
                .accessibility_parent(id),
        );
        let rows = count.div_ceil(cells.columns);
        let mut wanted = Vec::new();
        let mut visible = 0..0;
        show_rows(
            &mut inner,
            id.with("scroll"),
            area,
            &mut scroll,
            rows,
            cells.height,
            |ui, rows| {
                self.pointer(ui, &response, rows, cells, picture, state, &mut out);
                let shown = |rows: Range<usize>| {
                    (rows.start * cells.columns).min(count)..(rows.end * cells.columns).min(count)
                };
                visible = shown(rows.visible.clone());
                self.guest(ui, &response, state, &mut out);
                for item in visible.clone() {
                    let cell = cells.rect(rows, item);
                    paint(
                        ui, id, item, cell, picture, focused, state, source, &mut out,
                    );
                }
                if let Some(pulling) = state.pulling.as_ref().filter(|it| it.under_way)
                    && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
                {
                    pulling.band.paint(ui, rows, rows.view.left(), pos);
                }
                let page = rows.visible.len().max(1);
                let (start, end) = (rows.visible.start, rows.visible.end);
                wanted = visible
                    .clone()
                    .chain(shown(end..end + page))
                    .chain(shown(start.saturating_sub(page)..start))
                    .filter(|&item| source.picture(item) == Picture::Loading)
                    .collect();
            },
        );
        state.scroll = scroll;
        state.columns = cells.columns;
        state.height = cells.height;

        if state.renaming.is_some() && !out.rename_shown {
            // It was scrolled away. What was typed counts.
            finish_rename(state, source, true, &mut out);
        }
        if out.take_focus {
            response.request_focus();
        }
        if let Some(item) = out.asked {
            state.move_to(item, Modifiers::NONE);
            out.selection_changed = true;
            response.request_focus();
        }
        if let Some(node_id) = out.cursor_node {
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_active_descendant(node_id.accesskit_id());
            });
        }
        let border = Stroke::new(1.0, p.border);
        ui.painter()
            .rect_stroke(outer, RADIUS, border, StrokeKind::Inside);
        if focused {
            focus_ring(ui, outer);
        }
        if state.reveal {
            ui.request_repaint();
        }
        let response = match out.full_name {
            Some(name) if state.pulling.is_none() => response.on_hover_text(name),
            _ => response,
        };
        GridOutput {
            response,
            selection_changed: out.selection_changed,
            size_changed: out.size_changed,
            activated: out.activated,
            drag_started: out.drag_started.then(|| state.selection.iter().collect()),
            renamed: out.renamed,
            dropped: out.dropped,
            hovered: out.hovered,
            visible,
            wanted,
        }
    }

    /// Something is held over an item that takes it.
    fn guest(&self, ui: &Ui, response: &Response, state: &GridState, out: &mut Happened) {
        let Some(accept) = self.accept else {
            return;
        };
        let item = if drag::pointer(ui).is_some() {
            out.hovered
        } else {
            state.cursor
        };
        let Some(item) = item else {
            return;
        };
        let over = drag::quietly_over(ui, response, |carried| accept(carried, item));
        match over {
            Some(over) if over.dropped => out.dropped = Some((over.carried, item)),
            Some(_) => out.taking = Some(item),
            None => {}
        }
    }

    /// Another width or size puts items elsewhere. What was looked at stays.
    fn keep_place(&self, state: &mut GridState, cells: Cells, page: f32) {
        if state.height == 0.0 || (state.columns, state.height) == (cells.columns, cells.height) {
            return;
        }
        let height = f64::from(state.height);
        let row = |item: usize| (item / state.columns) as f64 * height;
        // The current item if it shows, or else the first one that does.
        let shows = |item: &usize| {
            let top = row(*item) - state.scroll.offset;
            top > -height && top < f64::from(page)
        };
        let first = (state.scroll.offset / height) as usize * state.columns;
        let item = state.cursor.filter(shows).unwrap_or(first);
        let below_top = row(item) - state.scroll.offset;
        let new_row = (item / cells.columns) as f64 * f64::from(cells.height);
        state.scroll.offset = new_row - below_top;
        state.pulling = None;
    }

    #[expect(clippy::too_many_arguments)]
    fn pointer(
        &self,
        ui: &Ui,
        response: &Response,
        rows: &Rows,
        cells: Cells,
        picture: f32,
        state: &mut GridState,
        out: &mut Happened,
    ) {
        let Some(pos) = ui.input(|input| input.pointer.interact_pos()) else {
            state.pulling = None;
            return;
        };
        let inside = response.contains_pointer() && rows.view.contains(pos);
        let cell = rows.at(pos.y).filter(|_| inside).and_then(|row| {
            let column = ((pos.x - rows.view.left()) / cells.width) as usize;
            let item = row * cells.columns + column;
            (column < cells.columns && item < state.count).then_some(item)
        });
        // The picture and the name, not the space around them.
        let item = cell.filter(|&item| {
            let cell = cells.rect(rows, item);
            let (above, below) = picture_and_name(cell, picture);
            above.contains(pos) || below.contains(pos)
        });
        out.hovered = item;
        let modifiers = ui.input(|input| input.modifiers);
        let (primary, secondary) = ui.input(|input| {
            (
                input.pointer.button_pressed(PointerButton::Primary),
                input.pointer.button_pressed(PointerButton::Secondary),
            )
        });
        let in_field = state.renaming.as_ref().is_some_and(|renaming| {
            let (_, field) = picture_and_name(cells.rect(rows, renaming.item), picture);
            field.contains(pos)
        });
        if (primary || secondary) && inside && !in_field {
            response.request_focus();
            state.pressed = None;
            state.pulling = None;
            let before = state.selection.clone();
            match item {
                Some(item) => {
                    let selected = state.selection.contains(item);
                    if secondary && selected {
                        state.cursor = Some(item);
                    } else if primary && modifiers.command && !modifiers.shift {
                        state.toggle(item);
                    } else if primary && !modifiers.shift && selected && state.selection.len() > 1 {
                        state.pressed = Some(item);
                        state.cursor = Some(item);
                    } else {
                        let modifiers = if primary { modifiers } else { Modifiers::NONE };
                        state.move_to(item, modifiers);
                    }
                    out.selection_changed = true;
                }
                None => {
                    if primary && !modifiers.any() && !state.selection.is_empty() {
                        state.selection.clear();
                        out.selection_changed = true;
                    }
                }
            }
            if primary {
                state.grabbed = self.drag_items && item.is_some() && !modifiers.shift;
                state.pulling = (!state.grabbed).then(|| Pulling {
                    band: Band::new(rows, rows.view.left(), pos),
                    base: if modifiers.command || modifiers.shift {
                        state.selection.clone()
                    } else {
                        RowSet::default()
                    },
                    before,
                    under_way: false,
                });
            }
        }
        if response.clicked()
            && let Some(item) = state.pressed.take()
        {
            state.move_to(item, Modifiers::NONE);
            out.selection_changed = true;
        }
        if response.drag_started_by(PointerButton::Primary) && std::mem::take(&mut state.grabbed) {
            state.pressed = None;
            out.drag_started = !state.selection.is_empty();
        }
        if response.double_clicked() && !modifiers.any() && !in_field {
            out.activated = item;
        }

        let Some(mut pulling) = state.pulling.take() else {
            return;
        };
        if response.dragged_by(PointerButton::Primary) {
            pulling.under_way = true;
            state.pressed = None;
            let touched = cells.within(rows, &pulling.band, pos, state.count);
            let mut selection = pulling.base.clone();
            for item in touched.iter() {
                selection.insert(item);
            }
            if selection != state.selection {
                state.selection = selection;
                out.selection_changed = true;
            }
            if let Some(item) = cell.or(touched.iter().next()) {
                // The keyboard goes on from here.
                state.cursor = Some(item);
                state.anchor = Some(item);
            }
            state.pulling = Some(pulling);
        } else if response.is_pointer_button_down_on() {
            state.pulling = Some(pulling);
        }
    }
}

#[derive(Default)]
struct Happened {
    selection_changed: bool,
    size_changed: bool,
    activated: Option<usize>,
    drag_started: bool,
    hovered: Option<usize>,
    cursor_node: Option<Id>,
    /// A screen reader wants this item.
    asked: Option<usize>,
    /// Of the item under the pointer, if it had no room.
    full_name: Option<String>,
    renamed: Option<(usize, String)>,
    rename_shown: bool,
    take_focus: bool,
    /// The item that would take what is held over it.
    taking: Option<usize>,
    dropped: Option<(Carried, usize)>,
}

fn picture_and_name(cell: Rect, picture: f32) -> (Rect, Rect) {
    let top = cell.top() + PAD;
    let corner = pos2(cell.center().x - picture / 2.0, top);
    let above = Rect::from_min_size(corner, Vec2::splat(picture));
    let below = Rect::from_min_max(
        pos2(cell.left() + PAD / 2.0, above.bottom()),
        pos2(cell.right() - PAD / 2.0, above.bottom() + NAME),
    );
    (above, below)
}

#[expect(clippy::too_many_arguments)]
fn paint<S: GridSource>(
    ui: &mut Ui,
    id: Id,
    item: usize,
    cell: Rect,
    picture: f32,
    focused: bool,
    state: &mut GridState,
    source: &S,
    out: &mut Happened,
) {
    let p = Palette::of(ui);
    let label = source.label(item);
    let selected = state.selection.contains(item);
    let item_id = id.with(("item", item));
    let mut item_ui = ui.new_child(
        UiBuilder::new()
            .scope_id(item_id)
            .max_rect(cell)
            .accessibility_role(Role::ListBoxOption),
    );
    describe(item_ui.ctx(), item_id, cell, |node| {
        node.set_label(label.as_ref());
        node.set_position_in_set(item);
        node.set_size_of_set(state.count);
        node.set_selected(selected);
        node.add_action(Action::Click);
    });
    if ui.input(|input| input.has_accesskit_action_request(item_id, Action::Click)) {
        out.asked = Some(item);
    }
    if state.cursor == Some(item) {
        out.cursor_node = Some(item_id);
    }

    let painter = &item_ui.painter().clone();
    let (above, below) = picture_and_name(cell, picture);
    let frame = cell.shrink(PAD / 2.0);
    let mut ink = if ui.is_enabled() {
        p.text
    } else {
        p.text_disabled
    };
    if selected {
        let fill = if focused {
            p.selection
        } else {
            p.selection_idle
        };
        painter.rect_filled(frame, RADIUS, fill);
        if focused {
            ink = p.on_selection;
        }
    } else if out.hovered == Some(item) {
        painter.rect_filled(frame, RADIUS, p.row_hover);
    }
    match source.picture(item) {
        Picture::Ready(texture, real) if real.min_elem() > 0.0 => {
            let shown = real * (picture / real.max_elem());
            let place = Rect::from_center_size(above.center(), shown);
            // On whole pixels, or it gets blurred.
            let place = place.round_to_pixels(painter.pixels_per_point());
            let all = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.image(texture, place, all, Color32::WHITE);
        }
        state => {
            painter.rect_filled(above.shrink(2.0), RADIUS, p.panel);
            let edge = (picture * 0.4).clamp(size::ICON, 48.0).round();
            let at = Rect::from_center_size(above.center(), Vec2::splat(edge));
            let strength = if state == Picture::Loading { 0.5 } else { 1.0 };
            let ink = p.text_weak.gamma_multiply(strength);
            source.icon(item).paint(painter, at, ink);
        }
    }
    if out.taking == Some(item) {
        let line = Stroke::new(2.0, p.accent);
        painter.rect_stroke(frame, RADIUS, line, StrokeKind::Inside);
    }
    if state.renaming.as_ref().is_some_and(|it| it.item == item) {
        rename(&mut item_ui, id, below, state, source, out);
        return;
    }
    let galley = elided(
        painter,
        label.as_ref(),
        body(),
        ink,
        below.width() - space::S,
    );
    if galley.elided && out.hovered == Some(item) {
        out.full_name = Some(label.into_owned());
    }
    let left = below.center().x - galley.size().x / 2.0;
    text_at(painter, left, below.center().y, galley);
    if focused && state.cursor == Some(item) {
        let line = Stroke::new(1.0, p.focus);
        painter.rect_stroke(frame, RADIUS, line, StrokeKind::Inside);
    }
}

/// The field for a new name, in the place of the old one.
fn rename<S: GridSource>(
    ui: &mut Ui,
    id: Id,
    place: Rect,
    state: &mut GridState,
    source: &S,
    out: &mut Happened,
) {
    let Some(renaming) = &mut state.renaming else {
        return;
    };
    out.rename_shown = true;
    let field_id = id.with("rename");
    let mut child = ui.new_child(UiBuilder::new().max_rect(place));
    // The click that opened the field would take the keyboard away from it
    // again, so it waits for the next frame.
    let clicked = child.input(|input| input.pointer.any_click());
    if clicked && !renaming.started {
        child.request_repaint();
    } else if !renaming.started {
        renaming.started = true;
        select_first(&child, field_id, source.rename_part(renaming.item));
        child.memory_mut(|memory| memory.request_focus(field_id));
    }
    let item = renaming.item;
    let wrong = |text: &str| {
        let same = text.trim() == source.label(item);
        (!same)
            .then(|| source.check_name(item, text.trim()).err())
            .flatten()
    };
    let shown = wrong(&renaming.text);
    let outcome = TextField::new("Name")
        .id(field_id)
        .invalid(shown.as_deref())
        .show(&mut child, &mut renaming.text);
    if !outcome.response.lost_focus() {
        return;
    }
    let (enter, escape) = child.input(|input| {
        (
            input.key_pressed(Key::Enter),
            input.key_pressed(Key::Escape),
        )
    });
    if enter && wrong(&renaming.text).is_some() {
        // It stays open and says why.
        child.memory_mut(|memory| memory.request_focus(field_id));
        return;
    }
    finish_rename(state, source, !escape, out);
    // The keyboard goes back to the grid.
    out.take_focus |= enter || escape;
}

fn finish_rename<S: GridSource>(state: &mut GridState, source: &S, keep: bool, out: &mut Happened) {
    let Some(Renaming { item, text, .. }) = state.renaming.take() else {
        return;
    };
    let name = text.trim();
    if keep
        && !name.is_empty()
        && item < source.count()
        && name != source.label(item)
        && source.check_name(item, name).is_ok()
    {
        out.renamed = Some((item, name.to_owned()));
    }
}

fn keyboard<S: GridSource>(
    ui: &Ui,
    state: &mut GridState,
    source: &S,
    page: usize,
    out: &mut Happened,
) {
    let ctx = ui.ctx();
    if state.pulling.is_some() {
        if take_key(ctx, Modifiers::NONE, Key::Escape) > 0
            && let Some(pulling) = state.pulling.take()
        {
            state.selection = pulling.before;
            out.selection_changed = true;
        }
        return;
    }
    let Some(last) = state.count.checked_sub(1) else {
        return;
    };
    let columns = state.columns;
    for modifiers in [
        Modifiers::NONE,
        Modifiers::SHIFT,
        Modifiers::COMMAND,
        Modifiers::COMMAND | Modifiers::SHIFT,
    ] {
        let mut go = |key: Key, to: &dyn Fn(usize, usize) -> usize| {
            let times = take_key(ctx, modifiers, key);
            if times == 0 {
                return;
            }
            let item = match state.cursor {
                Some(item) => to(item, times),
                None if key == Key::End => last,
                None => 0,
            };
            state.move_to(item.min(last), modifiers);
            out.selection_changed |= modifiers != Modifiers::COMMAND;
        };
        // Up and down stay in the column. From a row that is longer than the
        // last one, down goes to the last item.
        let up = |at: usize, rows: usize| at - (at / columns).min(rows) * columns;
        let down = |at: usize, rows: usize| {
            let rows = (last / columns - at / columns).min(rows);
            (at + rows * columns).min(last)
        };
        go(Key::ArrowRight, &|at, n| at + n);
        go(Key::ArrowLeft, &|at, n| at.saturating_sub(n));
        go(Key::ArrowDown, &down);
        go(Key::ArrowUp, &up);
        go(Key::PageDown, &|at, n| down(at, n * page));
        go(Key::PageUp, &|at, n| up(at, n * page));
        go(Key::Home, &|_, _| 0);
        go(Key::End, &|_, _| last);
    }
    if take_key(ctx, Modifiers::COMMAND, Key::A) > 0 {
        state.selection.fill(state.count);
        out.selection_changed = true;
    }
    if drag::picks_up(ctx) && !state.selection.is_empty() {
        out.drag_started = true;
    }
    if let Some(item) = state.cursor {
        if !state.typed.is_active(ctx) && take_key(ctx, Modifiers::NONE, Key::Space) > 0 {
            state.move_to(item, Modifiers::NONE);
            out.selection_changed = true;
        }
        if take_key(ctx, Modifiers::COMMAND, Key::Space) > 0 {
            state.toggle(item);
            out.selection_changed = true;
        }
        if take_key(ctx, Modifiers::NONE, Key::Enter) > 0 {
            out.activated = Some(item);
        }
        if source.can_rename(item) && take_key(ctx, Modifiers::NONE, Key::F2) > 0 {
            state.rename(source, item);
        }
    }
    let from = state.cursor.unwrap_or(last);
    let found = state.typed.find(ctx, from, state.count, |item, typed| {
        starts_with(&source.label(item), typed)
    });
    if let Some(item) = found {
        state.move_to(item, Modifiers::NONE);
        out.selection_changed = true;
    }
}

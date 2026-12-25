//! A table that stays fast with millions of rows.
//!
//! The rows belong to the application, which describes them through
//! [`TableSource`]. The table keeps the column widths, the sort order, the
//! selection and the scroll position in a [`TableState`], and only asks for
//! the cells that show.
//!
//! | Key | |
//! |---|---|
//! | Up, Down, Page Up, Page Down, Home, End | move; with Shift extend the selection, with Ctrl leave it |
//! | Left, Right | scroll sideways |
//! | Space, Ctrl+Space | select this row, add or remove it |
//! | Ctrl+A | select all rows |
//! | Enter | open the row |
//! | letters | go to the next row that starts with them |
//!
//! Tab goes to the column headers. There Enter sorts and Alt+Left and
//! Alt+Right change the width.

use std::borrow::Cow;
use std::cmp::Ordering;

use egui::accesskit::{Action, Orientation, Role, SortDirection};
use egui::{
    Align, CursorIcon, Id, Key, Modifiers, PointerButton, Rect, Response, Sense, Stroke,
    StrokeKind, Ui, UiBuilder, WidgetInfo, pos2, vec2,
};

use super::scroll::{RowScroll, Rows, scrollbar, show_rows};
use super::{TypeAhead, describe, elided, focus_ring, keep_keys, starts_with, take_key, text_at};
use crate::Icon;
use crate::theme::{Palette, RADIUS, body, body_medium, size, space};

/// The rows of a table. `Sync`, because sorting uses several threads.
pub trait TableSource: Sync {
    /// A number that changes whenever rows or values change.
    fn revision(&self) -> u64;
    fn row_count(&self) -> usize;
    fn cell(&self, row: usize, column: usize) -> Cow<'_, str>;

    /// The order of two rows by one column. Override this for numbers and
    /// dates; the default compares the text, with numbers inside it by value.
    fn compare(&self, a: usize, b: usize, column: usize) -> Ordering {
        natural_order(&self.cell(a, column), &self.cell(b, column))
    }

    /// Shown in front of the first column.
    fn icon(&self, _row: usize) -> Option<Icon> {
        None
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Column<'a> {
    pub name: &'a str,
    /// Width in points until the person changes it.
    pub width: f32,
    pub align: Align,
    pub sortable: bool,
}

impl<'a> Column<'a> {
    pub const fn new(name: &'a str, width: f32) -> Self {
        Self {
            name,
            width,
            align: Align::Min,
            sortable: true,
        }
    }

    /// Right-aligned, so digits of the same value stand below each other.
    pub const fn number(name: &'a str, width: f32) -> Self {
        Self {
            align: Align::Max,
            ..Self::new(name, width)
        }
    }

    pub const fn unsortable(mut self) -> Self {
        self.sortable = false;
        self
    }
}

/// A set of row numbers. Selecting a million rows takes 125 kB.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowSet {
    words: Vec<u64>,
    count: usize,
}

impl RowSet {
    pub fn contains(&self, row: usize) -> bool {
        self.words
            .get(row / 64)
            .is_some_and(|word| word >> (row % 64) & 1 == 1)
    }

    pub fn insert(&mut self, row: usize) {
        if self.words.len() <= row / 64 {
            self.words.resize(row / 64 + 1, 0);
        }
        let word = &mut self.words[row / 64];
        self.count += usize::from(*word >> (row % 64) & 1 == 0);
        *word |= 1 << (row % 64);
    }

    pub fn remove(&mut self, row: usize) {
        if self.contains(row) {
            self.words[row / 64] &= !(1 << (row % 64));
            self.count -= 1;
        }
    }

    pub fn clear(&mut self) {
        self.words.clear();
        self.count = 0;
    }

    fn fill(&mut self, rows: usize) {
        self.words = vec![u64::MAX; rows / 64];
        if !rows.is_multiple_of(64) {
            self.words.push((1 << (rows % 64)) - 1);
        }
        self.count = rows;
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// From the lowest row number up.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.words.iter().enumerate().flat_map(|(index, &word)| {
            let mut left = word;
            std::iter::from_fn(move || {
                let bit = (left != 0).then(|| left.trailing_zeros() as usize)?;
                left &= left - 1;
                Some(index * 64 + bit)
            })
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Sort {
    pub column: usize,
    pub descending: bool,
}

/// How the person set the table up. Belongs to the application; the widths and
/// the sorting are worth saving.
#[derive(Clone, Debug, Default)]
pub struct TableState {
    pub widths: Vec<f32>,
    pub sort: Option<Sort>,
    /// Selected rows, by their number in the source.
    pub selection: RowSet,
    pub scroll: RowScroll,
    /// Points scrolled to the right.
    pub sideways: f64,
    /// Source rows in the order they show. Empty while unsorted.
    order: Vec<u32>,
    sorted_for: Option<(u64, Sort)>,
    rows: usize,
    /// Position of the keyboard and of the start of a Shift selection, counted
    /// in rows as they show.
    cursor: Option<usize>,
    anchor: Option<usize>,
    /// Whether letting go of the button selects only this row.
    pressed: Option<usize>,
    typed: TypeAhead,
}

impl TableState {
    /// The source row the keyboard is on.
    pub fn cursor(&self) -> Option<usize> {
        self.cursor.map(|at| self.source_row(at))
    }

    /// The source row at a position from the top.
    pub fn source_row(&self, position: usize) -> usize {
        self.order
            .get(position)
            .map_or(position, |&row| row as usize)
    }

    /// Where a source row shows, counted from the top.
    pub fn position(&self, row: usize) -> Option<usize> {
        if self.order.is_empty() {
            (row < self.rows).then_some(row)
        } else {
            self.order.iter().position(|&r| r as usize == row)
        }
    }

    /// Selects one source row and brings it into view.
    pub fn select(&mut self, row: usize) {
        self.selection.clear();
        self.selection.insert(row);
        if let Some(position) = self.position(row) {
            self.cursor = Some(position);
            self.anchor = Some(position);
            self.scroll.reveal(position);
        }
    }

    /// Call this after adding or removing rows in the middle, so the selection
    /// stays on the same things. `new_place` says where an old row is now.
    pub fn rows_moved(&mut self, new_place: impl Fn(usize) -> Option<usize>) {
        let cursor = self.cursor().and_then(&new_place);
        let mut selection = RowSet::default();
        for row in self.selection.iter().filter_map(&new_place) {
            selection.insert(row);
        }
        self.selection = selection;
        self.sorted_for = None;
        self.order.clear();
        self.cursor = cursor;
        self.anchor = cursor;
        // Told, so a different number of rows is no surprise.
        self.rows = usize::MAX;
    }

    fn update<S: TableSource>(&mut self, source: &S, columns: usize) {
        let rows = source.row_count();
        if rows != self.rows {
            if self.rows != usize::MAX && rows < self.rows {
                // Row numbers may now mean something else.
                self.selection.clear();
                self.cursor = None;
                self.anchor = None;
            }
            self.rows = rows;
            self.sorted_for = None;
        }
        self.sort = self.sort.filter(|sort| sort.column < columns);
        let wanted = self.sort.map(|sort| (source.revision(), sort));
        if wanted == self.sorted_for && (wanted.is_some() || self.order.is_empty()) {
            return;
        }
        let cursor = self.cursor();
        self.order = match self.sort {
            Some(sort) => sorted(source, rows, sort),
            None => Vec::new(),
        };
        self.sorted_for = wanted;
        self.cursor = cursor.and_then(|row| self.position(row));
        self.anchor = self.cursor;
    }

    fn move_to(&mut self, position: usize, modifiers: Modifiers) {
        self.cursor = Some(position);
        self.scroll.reveal(position);
        if modifiers.shift {
            let anchor = self.anchor.unwrap_or(position);
            if !modifiers.command {
                self.selection.clear();
            }
            for at in anchor.min(position)..=anchor.max(position) {
                self.selection.insert(self.source_row(at));
            }
            self.anchor = Some(anchor);
        } else if !modifiers.command {
            self.selection.clear();
            self.selection.insert(self.source_row(position));
            self.anchor = Some(position);
        }
    }

    fn toggle(&mut self, position: usize) {
        let row = self.source_row(position);
        if self.selection.contains(row) {
            self.selection.remove(row);
        } else {
            self.selection.insert(row);
        }
        self.cursor = Some(position);
        self.anchor = Some(position);
    }
}

/// Sorts row numbers with all the processor's threads. Rows that compare equal
/// keep the order of the source, in both directions.
fn sorted<S: TableSource>(source: &S, rows: usize, sort: Sort) -> Vec<u32> {
    let mut order: Vec<u32> = (0..rows as u32).collect();
    let compare = |a: &u32, b: &u32| {
        let order = source.compare(*a as usize, *b as usize, sort.column);
        if sort.descending {
            order.reverse()
        } else {
            order
        }
    };
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    if rows < 20_000 || threads == 1 {
        order.sort_by(compare);
        return order;
    }
    let mut run = rows.div_ceil(threads);
    std::thread::scope(|scope| {
        for part in order.chunks_mut(run) {
            scope.spawn(move || part.sort_by(compare));
        }
    });
    let mut other = vec![0; rows];
    while run < rows {
        std::thread::scope(|scope| {
            for (from, to) in order.chunks(run * 2).zip(other.chunks_mut(run * 2)) {
                scope.spawn(move || merge(from, to, run, compare));
            }
        });
        std::mem::swap(&mut order, &mut other);
        run *= 2;
    }
    order
}

/// Puts two sorted runs together. The first one ends at `split`.
fn merge(from: &[u32], to: &mut [u32], split: usize, compare: impl Fn(&u32, &u32) -> Ordering) {
    let (mut left, mut right) = from.split_at(split.min(from.len()));
    for slot in to {
        let take_right = match (left.first(), right.first()) {
            (Some(a), Some(b)) => compare(a, b) == Ordering::Greater,
            (None, _) => true,
            (_, None) => false,
        };
        let side = if take_right { &mut right } else { &mut left };
        *slot = side[0];
        *side = &side[1..];
    }
}

/// Compares text the way people sort names: without regard to upper and lower
/// case, and `shot_9` before `shot_10`.
pub fn natural_order(a: &str, b: &str) -> Ordering {
    let (mut left, mut right) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (left.peek().copied(), right.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let number = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let digits: String =
                        std::iter::from_fn(|| chars.next_if(char::is_ascii_digit)).collect();
                    digits.trim_start_matches('0').to_owned()
                };
                let (x, y) = (number(&mut left), number(&mut right));
                let order = x.len().cmp(&y.len()).then_with(|| x.cmp(&y));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
                left.next();
                right.next();
            }
        }
    }
}

/// What happened in the table in this frame.
pub struct TableOutput {
    pub response: Response,
    pub selection_changed: bool,
    /// The sorting or a width changed. A good moment to save them.
    pub layout_changed: bool,
    /// Enter or a double click on this source row.
    pub activated: Option<usize>,
}

/// Shows a [`TableSource`].
#[must_use = "show it with .show(ui, state, source)"]
pub struct Table<'a> {
    name: &'a str,
    columns: &'a [Column<'a>],
    height: Option<f32>,
    empty: &'a str,
}

const ROW: f32 = size::CONTROL;
const HEADER: f32 = 24.0;
const NARROWEST: f32 = 24.0;
const PADDING: f32 = 6.0;

impl<'a> Table<'a> {
    pub fn new(name: &'a str, columns: &'a [Column<'a>]) -> Self {
        Self {
            name,
            columns,
            height: None,
            empty: "Nothing here yet",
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

    pub fn show<S: TableSource>(
        self,
        ui: &mut Ui,
        state: &mut TableState,
        source: &S,
    ) -> TableOutput {
        let id = ui.make_persistent_id(self.name);
        let height = self.height.unwrap_or_else(|| ui.available_height());
        let (_, outer) = ui.allocate_space(vec2(ui.available_width(), height));
        for column in self.columns.iter().skip(state.widths.len()) {
            state.widths.push(column.width);
        }
        state.widths.truncate(self.columns.len());
        state.update(source, self.columns.len());

        let mut out = Happened::default();
        let focused = ui.memory(|memory| memory.has_focus(id));
        if focused && ui.is_enabled() {
            let page = ((outer.height() - HEADER) / ROW) as usize;
            keyboard(ui, state, source, page.saturating_sub(1).max(1), &mut out);
        }
        let response = ui.interact(outer, id, Sense::CLICK | Sense::FOCUSABLE);
        if focused {
            keep_keys(ui, id, true, true, false);
        }
        let enabled = ui.is_enabled();
        response.widget_info(|| WidgetInfo::labeled(Role::Grid, enabled, self.name));
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_multiselectable();
            node.set_row_count(state.rows + 1);
            node.set_column_count(self.columns.len());
        });

        let p = Palette::of(ui);
        ui.painter().rect_filled(outer, RADIUS, p.field);
        let area = outer.shrink(1.0);
        let mut inner = ui.new_child(
            UiBuilder::new()
                .id_salt((id, "inside"))
                .max_rect(area)
                .accessibility_parent(id),
        );
        inner.shrink_clip_rect(area);
        let ui_inner = &mut inner;

        let (header, mut list) = area.split_top_bottom_at_y(area.top() + HEADER);
        let total: f32 = state.widths.iter().sum();
        // Leaves room for the vertical bar, which may cover the last column.
        let wide = total > area.width() - size::SCROLLBAR;
        if wide {
            let bar;
            (list, bar) = list.split_top_bottom_at_y(list.bottom() - size::SCROLLBAR);
            let bar = bar.with_max_x(bar.right() - size::SCROLLBAR);
            if ui_inner.rect_contains_pointer(area) {
                ui_inner.input_mut(|input| {
                    state.sideways -= f64::from(input.smooth_scroll_delta.x);
                    input.smooth_scroll_delta.x = 0.0;
                });
            }
            scrollbar(
                ui_inner,
                id.with("horizontal bar"),
                bar,
                Orientation::Horizontal,
                &mut state.sideways,
                f64::from(total),
            );
        } else {
            state.sideways = 0.0;
        }
        let pixel = 1.0 / ui_inner.pixels_per_point();
        let left = area.left() - ((state.sideways as f32) / pixel).round() * pixel;

        self.header(ui_inner, id, header, left, state, source, &mut out);
        // Sorting by a click shows in the same frame.
        state.update(source, self.columns.len());

        if state.rows == 0 {
            let galley = elided(
                ui_inner.painter(),
                self.empty,
                body(),
                p.text_weak,
                list.width() - 16.0,
            );
            text_at(
                ui_inner.painter(),
                list.left() + 8.0,
                list.top() + ROW / 2.0 + 2.0,
                galley,
            );
        }
        let mut scroll = state.scroll;
        let count = state.rows;
        show_rows(
            ui_inner,
            id.with("scroll"),
            list,
            &mut scroll,
            count,
            ROW,
            |ui, rows| {
                pointer(ui, &response, rows, state, &mut out);
                self.rows(ui, id, rows, left, focused, state, source, &mut out);
            },
        );
        if let Some(position) = out.reveal {
            scroll.reveal(position);
            ui.request_repaint();
        }
        state.scroll = scroll;

        if let Some(node_id) = out.cursor_node {
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_active_descendant(node_id.accesskit_id());
            });
        }
        if out.take_focus {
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
        TableOutput {
            response,
            selection_changed: out.selection_changed,
            layout_changed: out.layout_changed,
            activated: out.activated.map(|position| state.source_row(position)),
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn header<S: TableSource>(
        &self,
        ui: &mut Ui,
        id: Id,
        bar: Rect,
        left: f32,
        state: &mut TableState,
        source: &S,
        out: &mut Happened,
    ) {
        let p = Palette::of(ui);
        let mut ui = ui.new_child(
            UiBuilder::new()
                .scope_id(id.with("header"))
                .max_rect(bar)
                .accessibility_role(Role::Row),
        );
        ui.shrink_clip_rect(bar);
        describe(ui.ctx(), id.with("header"), bar, |node| {
            node.set_row_index(0)
        });
        let painter = ui.painter().clone();
        painter.rect_filled(bar, 0.0, p.bar);
        let mut x = left;
        // First the columns, then the handles, so the handles are on top.
        for (index, column) in self.columns.iter().enumerate() {
            let rect =
                Rect::from_min_size(pos2(x, bar.top()), vec2(state.widths[index], bar.height()));
            x = rect.right();
            let column_id = id.with(("column", index));
            let focused = ui.memory(|memory| memory.has_focus(column_id));
            if focused {
                let ctx = ui.ctx();
                let wider = take_key(ctx, Modifiers::ALT, Key::ArrowRight) as f32
                    - take_key(ctx, Modifiers::ALT, Key::ArrowLeft) as f32;
                if wider != 0.0 {
                    state.widths[index] = (state.widths[index] + wider * 8.0).max(NARROWEST);
                    out.layout_changed = true;
                }
                if rect.left() < bar.left() || rect.right() > bar.right() {
                    // Tab can reach a column that is scrolled away.
                    state.sideways = f64::from((rect.left() - left).max(0.0));
                    ui.ctx().request_repaint();
                }
            }
            let sense = if column.sortable {
                Sense::click()
            } else {
                Sense::FOCUSABLE | Sense::HOVER
            };
            let response = ui.interact(rect, column_id, sense);
            let sort = state.sort.filter(|sort| sort.column == index);
            let enabled = ui.is_enabled();
            response.widget_info(|| WidgetInfo::labeled(Role::ColumnHeader, enabled, column.name));
            ui.ctx().accesskit_node_builder(column_id, |node| {
                node.set_column_index(index);
                if let Some(sort) = sort {
                    node.set_sort_direction(if sort.descending {
                        SortDirection::Descending
                    } else {
                        SortDirection::Ascending
                    });
                }
            });
            if response.clicked() {
                // Up, down, and back to the order of the source.
                state.sort = match sort {
                    None => Some(Sort {
                        column: index,
                        descending: false,
                    }),
                    Some(sort) if !sort.descending => Some(Sort {
                        column: index,
                        descending: true,
                    }),
                    Some(_) => None,
                };
                out.layout_changed = true;
            }
            if !ui.is_rect_visible(rect) {
                continue;
            }
            if response.hovered() && column.sortable {
                painter.rect_filled(rect, 0.0, p.button_hover);
            }
            let mut text = rect.shrink2(vec2(PADDING, 0.0));
            if let Some(sort) = sort {
                let arrow = if sort.descending {
                    Icon::SortDown
                } else {
                    Icon::SortUp
                };
                let at = Rect::from_center_size(
                    pos2(text.right() - 5.0, rect.center().y),
                    egui::Vec2::splat(12.0),
                );
                arrow.paint(&painter, at, p.text_weak);
                text.max.x -= 14.0;
            }
            let galley = elided(&painter, column.name, body_medium(), p.text, text.width());
            let at = match column.align {
                Align::Max => text.right() - galley.size().x,
                Align::Center => text.center().x - galley.size().x / 2.0,
                Align::Min => text.left(),
            };
            text_at(&painter, at, rect.center().y, galley);
            if focused {
                focus_ring(&ui, rect);
            }
        }
        let mut x = left;
        for index in 0..self.columns.len() {
            x += state.widths[index];
            let handle = Rect::from_x_y_ranges(x - 4.0..=x + 4.0, bar.y_range());
            let handle_id = id.with(("resize", index));
            let response = ui.interact(handle, handle_id, Sense::CLICK | Sense::DRAG);
            if response.hovered() || response.dragged() {
                ui.set_cursor_icon(CursorIcon::ResizeColumn);
            }
            if response.drag_started() || response.is_pointer_button_down_on() {
                if ui.input(|input| input.pointer.primary_pressed())
                    && let Some(pos) = response.interact_pointer_pos()
                {
                    super::store(&ui, handle_id, pos.x - state.widths[index]);
                }
                if response.dragged()
                    && let Some(pos) = response.interact_pointer_pos()
                {
                    let start: f32 = super::load(&ui, handle_id);
                    let width = (pos.x - start).round().max(NARROWEST);
                    if width != state.widths[index] {
                        state.widths[index] = width;
                        out.layout_changed = true;
                    }
                }
            }
            if response.double_clicked() {
                state.widths[index] = self.fitting_width(&ui, index, state, source);
                out.layout_changed = true;
            }
            let color = if response.hovered() || response.dragged() {
                p.accent
            } else {
                p.border
            };
            let line = ui.painter().round_to_pixel_center(x - 0.5);
            painter.vline(
                line,
                bar.shrink2(vec2(0.0, 4.0)).y_range(),
                Stroke::new(1.0, color),
            );
        }
        let y = ui.painter().round_to_pixel_center(bar.bottom() - 0.5);
        painter.hline(bar.x_range(), y, Stroke::new(1.0, p.border));
    }

    /// Wide enough for the name and for the rows around the ones that show.
    fn fitting_width<S: TableSource>(
        &self,
        ui: &Ui,
        column: usize,
        state: &TableState,
        source: &S,
    ) -> f32 {
        let measure = |text: String, font| {
            ui.painter()
                .layout_no_wrap(text, font, egui::Color32::PLACEHOLDER)
                .size()
                .x
        };
        let mut width = measure(self.columns[column].name.to_owned(), body_medium()) + 14.0;
        let first = (state.scroll.offset / f64::from(ROW)) as usize;
        for position in first..state.rows.min(first + 200) {
            let row = state.source_row(position);
            let icon = if column == 0 && source.icon(row).is_some() {
                size::ICON + space::S
            } else {
                0.0
            };
            let text = source.cell(row, column).into_owned();
            width = width.max(icon + measure(text, body()));
        }
        (width + 2.0 * PADDING + 1.0).ceil().clamp(NARROWEST, 800.0)
    }

    #[expect(clippy::too_many_arguments)]
    fn rows<S: TableSource>(
        &self,
        ui: &mut Ui,
        id: Id,
        rows: &Rows,
        left: f32,
        focused: bool,
        state: &mut TableState,
        source: &S,
        out: &mut Happened,
    ) {
        let p = Palette::of(ui);
        let enabled = ui.is_enabled();
        let hovered = ui
            .input(|input| input.pointer.hover_pos())
            .filter(|&pos| ui.rect_contains_pointer(rows.view) && rows.view.contains(pos))
            .and_then(|pos| rows.at(pos.y));
        let mut asked = None;
        for position in rows.visible.clone() {
            let row = state.source_row(position);
            let rect = rows.rect(position);
            let row_id = id.with(("row", row));
            let selected = state.selection.contains(row);
            let row_ui = ui.new_child(
                UiBuilder::new()
                    .scope_id(row_id)
                    .max_rect(rect)
                    .accessibility_role(Role::Row),
            );
            describe(row_ui.ctx(), row_id, rect, |node| {
                node.set_label(source.cell(row, 0).as_ref());
                node.set_row_index(position + 1);
                node.set_selected(selected);
                node.add_action(Action::Click);
            });
            if ui.input(|input| input.has_accesskit_action_request(row_id, Action::Click)) {
                asked = Some(position);
            }
            if state.cursor == Some(position) {
                out.cursor_node = Some(row_id);
            }

            let painter = row_ui.painter();
            let mut ink = if enabled { p.text } else { p.text_disabled };
            let mut weak = p.text_weak;
            if selected {
                let fill = if focused {
                    p.selection
                } else {
                    p.selection_idle
                };
                painter.rect_filled(rect, 0.0, fill);
                if focused {
                    ink = p.on_selection;
                    weak = p.on_selection;
                }
            } else if hovered == Some(position) {
                painter.rect_filled(rect, 0.0, p.row_hover);
            } else if position % 2 == 1 {
                painter.rect_filled(rect, 0.0, p.stripe);
            }
            let mut x = left;
            for (index, column) in self.columns.iter().enumerate() {
                let cell = Rect::from_min_size(
                    pos2(x, rect.top()),
                    vec2(state.widths[index], rect.height()),
                );
                x = cell.right();
                if cell.right() < rows.view.left() || cell.left() > rows.view.right() {
                    continue;
                }
                let text = source.cell(row, index);
                let cell_id = row_id.with(index);
                row_ui.interact(cell, cell_id, Sense::hover());
                describe(row_ui.ctx(), cell_id, cell, |node| {
                    node.set_role(Role::GridCell);
                    node.set_label(text.as_ref());
                    node.set_column_index(index);
                    node.set_row_index(position + 1);
                });
                let mut inside = cell.shrink2(vec2(PADDING, 0.0));
                if index == 0
                    && let Some(icon) = source.icon(row)
                {
                    let at = Rect::from_min_size(
                        pos2(inside.left(), rect.center().y - size::ICON / 2.0),
                        egui::Vec2::splat(size::ICON),
                    );
                    icon.paint(
                        &painter.with_clip_rect(cell.intersect(ui.clip_rect())),
                        at,
                        weak,
                    );
                    inside.min.x += size::ICON + space::S;
                }
                if inside.width() < 4.0 {
                    continue;
                }
                let galley = elided(painter, text.as_ref(), body(), ink, inside.width());
                let at = match column.align {
                    Align::Max => inside.right() - galley.size().x,
                    Align::Center => inside.center().x - galley.size().x / 2.0,
                    Align::Min => inside.left(),
                };
                text_at(painter, at, rect.center().y, galley);
            }
            if focused && state.cursor == Some(position) {
                painter.rect_stroke(rect, 0.0, Stroke::new(1.0, p.focus), StrokeKind::Inside);
            }
        }
        if let Some(position) = asked {
            state.move_to(position, Modifiers::NONE);
            out.selection_changed = true;
            out.take_focus = true;
        }
    }
}

#[derive(Default)]
struct Happened {
    selection_changed: bool,
    layout_changed: bool,
    activated: Option<usize>,
    cursor_node: Option<Id>,
    reveal: Option<usize>,
    take_focus: bool,
}

fn keyboard<S: TableSource>(
    ui: &Ui,
    state: &mut TableState,
    source: &S,
    page: usize,
    out: &mut Happened,
) {
    let ctx = ui.ctx();
    for (key, amount) in [(Key::ArrowLeft, -40.0), (Key::ArrowRight, 40.0)] {
        state.sideways += take_key(ctx, Modifiers::NONE, key) as f64 * amount;
    }
    let Some(last) = state.rows.checked_sub(1) else {
        return;
    };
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
            let position = match state.cursor {
                Some(position) => to(position, times),
                None if key == Key::End => last,
                None => 0,
            };
            state.move_to(position.min(last), modifiers);
            out.selection_changed |= modifiers != Modifiers::COMMAND;
        };
        go(Key::ArrowDown, &|at, n| at + n);
        go(Key::ArrowUp, &|at, n| at.saturating_sub(n));
        go(Key::PageDown, &|at, n| at + n * page);
        go(Key::PageUp, &|at, n| at.saturating_sub(n * page));
        go(Key::Home, &|_, _| 0);
        go(Key::End, &|_, _| last);
    }
    if take_key(ctx, Modifiers::COMMAND, Key::A) > 0 {
        state.selection.fill(state.rows);
        out.selection_changed = true;
    }
    if let Some(position) = state.cursor {
        if !state.typed.is_active(ctx) && take_key(ctx, Modifiers::NONE, Key::Space) > 0 {
            state.move_to(position, Modifiers::NONE);
            out.selection_changed = true;
        }
        if take_key(ctx, Modifiers::COMMAND, Key::Space) > 0 {
            state.toggle(position);
            out.selection_changed = true;
        }
        if take_key(ctx, Modifiers::NONE, Key::Enter) > 0 {
            out.activated = Some(position);
        }
    }
    // Letters look in the column the table is sorted by.
    let column = state.sort.map_or(0, |sort| sort.column);
    let from = state.cursor.unwrap_or(last);
    let mut typed = std::mem::take(&mut state.typed);
    let found = typed.find(ctx, from, state.rows, |position, typed| {
        starts_with(&source.cell(state.source_row(position), column), typed)
    });
    state.typed = typed;
    if let Some(position) = found {
        state.move_to(position, Modifiers::NONE);
        out.selection_changed = true;
    }
}

fn pointer(ui: &Ui, response: &Response, rows: &Rows, state: &mut TableState, out: &mut Happened) {
    let Some(pos) = ui.input(|input| input.pointer.interact_pos()) else {
        return;
    };
    if !response.contains_pointer() || !rows.view.contains(pos) {
        return;
    }
    let modifiers = ui.input(|input| input.modifiers);
    let (primary, secondary) = ui.input(|input| {
        (
            input.pointer.button_pressed(PointerButton::Primary),
            input.pointer.button_pressed(PointerButton::Secondary),
        )
    });
    let position = rows.at(pos.y);
    if primary || secondary {
        response.request_focus();
        state.pressed = None;
        match position {
            Some(position) => {
                let selected = state.selection.contains(state.source_row(position));
                if secondary && selected {
                    state.cursor = Some(position);
                } else if primary && modifiers.command && !modifiers.shift {
                    state.toggle(position);
                } else if primary && !modifiers.shift && selected && state.selection.len() > 1 {
                    state.pressed = Some(position);
                    state.cursor = Some(position);
                } else {
                    let modifiers = if primary { modifiers } else { Modifiers::NONE };
                    state.move_to(position, modifiers);
                    // Only rows cut off at the edge need to move.
                    out.reveal = Some(position);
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
    }
    if response.clicked()
        && let Some(position) = state.pressed.take()
    {
        state.move_to(position, Modifiers::NONE);
        out.selection_changed = true;
    }
    if response.double_clicked() && !modifiers.any() {
        out.activated = position;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Numbers(Vec<u32>);

    impl TableSource for Numbers {
        fn revision(&self) -> u64 {
            0
        }
        fn row_count(&self) -> usize {
            self.0.len()
        }
        fn cell(&self, row: usize, _: usize) -> Cow<'_, str> {
            self.0[row].to_string().into()
        }
        fn compare(&self, a: usize, b: usize, _: usize) -> Ordering {
            self.0[a].cmp(&self.0[b])
        }
    }

    #[test]
    fn sorting_with_threads_is_the_same_as_without_and_stable() {
        let mut seed = 1u32;
        for rows in [0, 1, 19_999, 20_000, 20_001, 100_003] {
            let numbers = Numbers(
                (0..rows)
                    .map(|_| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (seed >> 16) % 500
                    })
                    .collect(),
            );
            for descending in [false, true] {
                let sort = Sort {
                    column: 0,
                    descending,
                };
                let mut expected: Vec<u32> = (0..rows).collect();
                expected.sort_by_key(|&row| {
                    let value = i64::from(numbers.0[row as usize]);
                    if descending { -value } else { value }
                });
                assert_eq!(sorted(&numbers, rows as usize, sort), expected);
            }
        }
    }

    #[test]
    fn names_with_numbers_sort_by_value() {
        let mut names = ["shot_10", "Shot_9", "shot_010b", "alpha", "shot_9b", "Über"];
        names.sort_by(|a, b| natural_order(a, b));
        assert_eq!(
            names,
            ["alpha", "Shot_9", "shot_9b", "shot_10", "shot_010b", "Über"]
        );
        assert_eq!(natural_order("a", "A"), "a".cmp("A"), "no two names tie");
    }

    #[test]
    fn a_row_set_counts_and_lists() {
        let mut set = RowSet::default();
        for row in [3, 64, 200, 64] {
            set.insert(row);
        }
        assert_eq!(
            (set.len(), set.iter().collect::<Vec<_>>()),
            (3, vec![3, 64, 200])
        );
        set.remove(64);
        set.remove(65);
        set.remove(9999);
        assert_eq!(set.iter().collect::<Vec<_>>(), [3, 200]);
        set.fill(130);
        assert_eq!((set.len(), set.iter().count()), (130, 130));
        assert!(set.contains(129) && !set.contains(130));
    }
}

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
//! | F2 | edit the cell, in a table that is [`editable`](Table::editable) |
//! | Ctrl+Shift+D | pick the selected rows up, to drop them on another control |
//! | letters | go to the next row that starts with them |
//!
//! In an editable table Left and Right go from cell to cell. While a cell is
//! edited, Enter keeps the text, Escape brings the old one back, and Tab goes
//! on to the next cell.
//!
//! Dragging over rows selects them with a rectangle; with Ctrl it adds to the
//! selection. If [`rows can be dragged`](Table::drag_rows), a drag that begins
//! on a name or on a selected row takes the selected rows along instead. Rows
//! can take what is dropped on them, see [`Table::accept`].
//!
//! Tab goes to the column headers. There Enter sorts, Alt+Left and Alt+Right
//! change the width, and Alt+Shift+Left and Alt+Shift+Right move the column. The
//! mouse drags a header to its new place.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::ops::Range;
use std::time::{Duration, Instant};

use egui::accesskit::{Action, ActionData, Orientation, Role, SortDirection};
use egui::{
    Align, CursorIcon, Id, Key, Modifiers, PointerButton, Rect, Response, Sense, Stroke,
    StrokeKind, Ui, UiBuilder, WidgetInfo, pos2, vec2,
};

use super::band::Band;
use super::drag::{self, Carried};
use super::scroll::{RowScroll, Rows, scroll_at_edges, scrollbar, show_rows};
use super::sorting::Sorting;
use super::text::{TextField, select_all};
use super::{TypeAhead, describe, elided, focus_ring, keep_keys, starts_with, take_key, text_at};
use crate::theme::{Palette, RADIUS, body, body_medium, size, space};
use crate::{Edit, Icon};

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

    /// Whether a cell of an [`editable`](Table::editable) table can be changed.
    fn can_edit(&self, _row: usize, _column: usize) -> bool {
        true
    }

    /// The text to start editing with, such as a number without its unit.
    fn edit_text(&self, row: usize, column: usize) -> String {
        self.cell(row, column).into_owned()
    }

    /// What is wrong with a cell as it is. It gets a mark, and pointing at it says why.
    fn problem(&self, _row: usize, _column: usize) -> Option<CellProblem> {
        None
    }

    /// Says what is wrong with a new text. It shows at the cell, and Enter does
    /// not take the text.
    fn check(&self, _row: usize, _column: usize, _text: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Something about a cell that somebody should look at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellProblem {
    pub text: String,
    /// It is wrong, and not only something that could be better.
    pub error: bool,
}

/// A new text for a cell, for the application to put into its source. It is one
/// undo step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellChange {
    pub row: usize,
    pub column: usize,
    pub text: String,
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

    pub(crate) fn insert_range(&mut self, rows: Range<usize>) {
        let mut row = rows.start;
        while row < rows.end {
            if row.is_multiple_of(64) && row + 64 <= rows.end {
                if self.words.len() <= row / 64 {
                    self.words.resize(row / 64 + 1, 0);
                }
                let word = &mut self.words[row / 64];
                self.count += word.count_zeros() as usize;
                *word = u64::MAX;
                row += 64;
            } else {
                self.insert(row);
                row += 1;
            }
        }
    }

    pub(crate) fn fill(&mut self, rows: usize) {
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

/// A cell being typed in.
#[derive(Clone, Debug)]
struct Editing {
    row: usize,
    column: usize,
    text: String,
    started: bool,
}

/// Rows being selected with a rectangle.
#[derive(Clone, Debug)]
struct Pulling {
    band: Band,
    /// What stays selected.
    base: RowSet,
    /// What was selected before.
    before: RowSet,
    rows: Range<usize>,
    /// It moved far enough to be no click.
    under_way: bool,
}

/// Time one frame may spend on sorting. Very long tables take several.
const SORTING: Duration = Duration::from_millis(4);

/// How the person set the table up. Belongs to the application; the widths, the
/// order of the columns and the sorting are worth saving.
#[derive(Clone, Debug, Default)]
pub struct TableState {
    pub widths: Vec<f32>,
    /// The columns from left to right, by their number in the list given to
    /// [`Table::new`].
    pub columns: Vec<usize>,
    pub sort: Option<Sort>,
    /// Selected rows, by their number in the source.
    pub selection: RowSet,
    pub scroll: RowScroll,
    /// Points scrolled to the right.
    pub sideways: f64,
    /// Source rows in the order they show. Empty while unsorted.
    order: Vec<u32>,
    sorted_for: Option<(u64, Sort)>,
    sorting: Option<((u64, Sort), Sorting)>,
    /// How often in a row the sorting had to start again.
    restarts: u32,
    rows: usize,
    /// Position of the keyboard and of the start of a Shift selection, counted
    /// in rows as they show.
    cursor: Option<usize>,
    anchor: Option<usize>,
    /// The cell the keyboard is in, counted from the left.
    place: usize,
    reveal_cell: bool,
    editing: Option<Editing>,
    /// Whether letting go of the button selects only this row.
    pressed: Option<usize>,
    /// Whether a drag takes the selected rows along.
    grabbed: bool,
    pulling: Option<Pulling>,
    /// The column whose header is dragged, and where the pointer holds it.
    moving: Option<(usize, f32)>,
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
        self.editing = self.editing.take().and_then(|mut editing| {
            editing.row = new_place(editing.row)?;
            Some(editing)
        });
        self.selection = selection;
        self.sorted_for = None;
        self.sorting = None;
        self.pulling = None;
        self.order.clear();
        self.cursor = cursor;
        self.anchor = cursor;
        // Told, so a different number of rows is no surprise.
        self.rows = usize::MAX;
    }

    fn update<S: TableSource>(&mut self, source: &S, columns: usize) {
        let mut seen = vec![false; columns];
        self.columns
            .retain(|&column| column < columns && !std::mem::replace(&mut seen[column], true));
        self.columns
            .extend((0..columns).filter(|&column| !seen[column]));
        self.place = self.place.min(columns.saturating_sub(1));

        let rows = source.row_count();
        if rows != self.rows {
            if self.rows != usize::MAX && rows < self.rows {
                // Row numbers may now mean something else.
                self.selection.clear();
                self.cursor = None;
                self.anchor = None;
                self.editing = None;
            }
            if !self.order.is_empty() {
                // Still shows while the new order is worked out.
                self.order.retain(|&row| (row as usize) < rows);
                self.order.extend(self.rows as u32..rows as u32);
            }
            self.pulling = None;
            self.rows = rows;
            self.sorted_for = None;
        }
        self.sort = self.sort.filter(|sort| sort.column < columns);
        let Some(sort) = self.sort else {
            if !self.order.is_empty() {
                self.put_in_order(Vec::new());
            }
            self.sorted_for = None;
            self.sorting = None;
            self.restarts = 0;
            return;
        };
        let wanted = (source.revision(), sort);
        if self.sorted_for == Some(wanted) {
            self.sorting = None;
            return;
        }
        let under_way = self.sorting.as_ref();
        if !under_way.is_some_and(|(what, by)| *what == wanted && by.rows() == rows) {
            let again = under_way.is_some_and(|(what, _)| what.1 == sort);
            self.restarts = if again { self.restarts + 1 } else { 0 };
            self.sorting = Some((wanted, Sorting::new(rows)));
        }
    }

    /// Sorts for a few milliseconds. The old order shows until it is done.
    fn sort_on<S: TableSource>(&mut self, source: &S) {
        let Some((what, sorting)) = &mut self.sorting else {
            return;
        };
        let what = *what;
        let sort = what.1;
        // Rows that change on every frame would keep it from ever ending.
        let until = (self.restarts < 8).then(|| Instant::now() + SORTING);
        let order = sorting.work(until, |&a, &b| {
            let order = source.compare(a as usize, b as usize, sort.column);
            if sort.descending {
                order.reverse()
            } else {
                order
            }
        });
        if let Some(order) = order {
            self.sorting = None;
            self.restarts = 0;
            self.sorted_for = Some(what);
            self.put_in_order(order);
        }
    }

    /// Keeps the keyboard on the same row.
    fn put_in_order(&mut self, order: Vec<u32>) {
        let cursor = self.cursor();
        self.order = order;
        self.cursor = cursor.and_then(|row| self.position(row));
        self.anchor = self.cursor;
        self.pressed = None;
        self.pulling = None;
    }

    /// Whether rows are being sorted. The old order shows until it is done.
    pub fn is_sorting(&self) -> bool {
        self.sorting.is_some()
    }

    /// The selected rows of the source, in the order they show.
    pub fn selected(&self) -> Vec<usize> {
        if self.order.is_empty() {
            self.selection.iter().collect()
        } else {
            let rows = self.order.iter().map(|&row| row as usize);
            rows.filter(|&row| self.selection.contains(row)).collect()
        }
    }

    /// Starts typing in a cell, as F2 does.
    pub fn edit<S: TableSource>(&mut self, source: &S, row: usize, column: usize) {
        self.editing = Some(Editing {
            row,
            column,
            text: source.edit_text(row, column),
            started: false,
        });
        if let Some(position) = self.position(row) {
            self.cursor = Some(position);
            self.scroll.reveal(position);
        }
        self.place = self.place_of(column);
        self.reveal_cell = true;
    }

    fn place_of(&self, column: usize) -> usize {
        let place = self.columns.iter().position(|&known| known == column);
        place.unwrap_or(self.place)
    }

    /// The column at a place on the screen, counted from the left.
    fn place_at(&self, left: f32, x: f32) -> Option<usize> {
        let mut right = left;
        self.columns.iter().position(|&column| {
            right += self.widths[column];
            x < right
        })
    }

    /// The next cell that can be edited, along the rows as they show.
    fn next_cell<S: TableSource>(&self, source: &S, back: bool) -> Option<(usize, usize)> {
        /// Further away is no neighbour any more.
        const ROWS: usize = 200;
        let wide = self.columns.len();
        let start = self.cursor? * wide + self.place;
        let all = self.rows * wide;
        (1..=ROWS * wide)
            .map_while(|step| {
                if back {
                    start.checked_sub(step)
                } else {
                    Some(start + step).filter(|&at| at < all)
                }
            })
            .map(|at| (self.source_row(at / wide), self.columns[at % wide]))
            .find(|&(row, column)| source.can_edit(row, column))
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

/// Compares text the way people sort names: without regard to upper and lower
/// case, and `shot_9` before `shot_10`.
pub fn natural_order(a: &str, b: &str) -> Ordering {
    // Takes the digits at the start of `rest`, without zeros before them.
    fn number<'a>(rest: &mut &'a str) -> &'a str {
        let end = rest.find(|c: char| !c.is_ascii_digit());
        let (digits, after) = rest.split_at(end.unwrap_or(rest.len()));
        *rest = after;
        digits.trim_start_matches('0')
    }
    let (mut left, mut right) = (a, b);
    loop {
        match (left.chars().next(), right.chars().next()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (x, y) = (number(&mut left), number(&mut right));
                let order = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
                left = &left[x.len_utf8()..];
                right = &right[y.len_utf8()..];
            }
        }
    }
}

/// What happened in the table in this frame.
pub struct TableOutput {
    pub response: Response,
    pub selection_changed: bool,
    /// The sorting, a width or the order of the columns changed. A good moment
    /// to save them.
    pub layout_changed: bool,
    /// Enter or a double click on this source row.
    pub activated: Option<usize>,
    /// A cell to change in the source.
    pub change: Option<CellChange>,
    /// Goes with `change`, which is over as soon as it is made.
    pub edit: Edit,
    /// A drag of these source rows began, in the order they show. Call
    /// [`drag::carry`] to let other controls and 3D views take them.
    pub drag_started: Option<Vec<usize>>,
    /// Something was dropped on this source row. See [`Table::accept`].
    pub dropped: Option<(Carried, usize)>,
    /// The source row under the pointer.
    pub hovered: Option<usize>,
}

/// Whether something may be dropped on this source row.
type Accept<'a> = &'a dyn Fn(&Carried, usize) -> bool;

/// Shows a [`TableSource`].
#[must_use = "show it with .show(ui, state, source)"]
pub struct Table<'a> {
    name: &'a str,
    columns: &'a [Column<'a>],
    height: Option<f32>,
    empty: &'a str,
    editable: bool,
    drag_rows: bool,
    accept: Option<Accept<'a>>,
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
            editable: false,
            drag_rows: false,
            accept: None,
        }
    }

    /// Lets the person change cells in place, where
    /// [`TableSource::can_edit`] allows it.
    pub fn editable(mut self) -> Self {
        self.editable = true;
        self
    }

    /// Lets the person drag rows out of the table. See
    /// [`TableOutput::drag_started`].
    pub fn drag_rows(mut self) -> Self {
        self.drag_rows = true;
        self
    }

    /// Takes things that are dragged onto a row, from this table or from
    /// another control, such as files onto a folder. `accept` says which source
    /// row takes them. With the keyboard, that is the current row.
    pub fn accept(mut self, accept: Accept<'a>) -> Self {
        self.accept = Some(accept);
        self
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
            let page = page.saturating_sub(1).max(1);
            keyboard(ui, state, source, page, self.editable, &mut out);
        }
        let response = ui.interact(outer, id, Sense::click_and_drag());
        if focused {
            let busy = state.pulling.is_some() || state.moving.is_some();
            keep_keys(ui, id, true, true, busy);
        }
        let enabled = ui.is_enabled();
        response.widget_info(|| WidgetInfo::labeled(Role::Grid, enabled, self.name));
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_multiselectable();
            node.set_row_count(state.rows + 1);
            node.set_column_count(self.columns.len());
            if state.sorting.is_some() {
                node.set_busy();
            }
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
        if std::mem::take(&mut state.reveal_cell) && wide {
            let before = &state.columns[..state.place];
            let start: f32 = before.iter().map(|&column| state.widths[column]).sum();
            let width = state.widths[state.columns[state.place]];
            let page = area.width() - size::SCROLLBAR;
            let last = f64::from((start + width - page).min(start));
            state.sideways = state.sideways.max(last).min(f64::from(start));
        }
        let pixel = 1.0 / ui_inner.pixels_per_point();
        let left = area.left() - ((state.sideways as f32) / pixel).round() * pixel;

        out.column = state.columns.get(state.place).copied();
        let fitting = |ui: &Ui, column: usize, state: &TableState| {
            self.fitting_width(ui, column, state, source)
        };
        self.header(ui_inner, id, header, list, left, state, &fitting, &mut out);
        // Sorting by a click shows in the same frame, if it is quick.
        state.update(source, self.columns.len());
        state.sort_on(source);
        if state.is_sorting() {
            ui_inner.request_repaint();
        }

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
        if state
            .pulling
            .as_ref()
            .is_some_and(|pulling| pulling.under_way)
        {
            scroll_at_edges(ui_inner, list, ROW, &mut scroll);
        }
        let count = state.rows;
        show_rows(
            ui_inner,
            id.with("scroll"),
            list,
            &mut scroll,
            count,
            ROW,
            |ui, rows| {
                self.pointer(ui, &response, rows, left, state, source, &mut out);
                self.guest(ui, &response, rows, state, &mut out);
                self.rows(ui, id, rows, left, focused, state, source, &mut out);
            },
        );
        if let Some(position) = out.reveal {
            scroll.reveal(position);
            ui.request_repaint();
        }
        state.scroll = scroll;
        if state.editing.is_some() && !out.edit_shown {
            // Its row was scrolled away or is gone. What was typed counts.
            finish_edit(state, source, true, &mut out);
        }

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
            edit: Edit::instant_if(out.change.is_some()),
            change: out.change,
            drag_started: out.drag_started.then(|| state.selected()),
            dropped: out.dropped,
            hovered: out.under_pointer.map(|position| state.source_row(position)),
        }
    }

    /// Something is held over a row that takes it.
    fn guest(
        &self,
        ui: &Ui,
        response: &Response,
        rows: &Rows,
        state: &TableState,
        out: &mut Happened,
    ) {
        let Some(accept) = self.accept else {
            return;
        };
        let position = match drag::pointer(ui) {
            Some(pos) => rows.at(pos.y).filter(|_| rows.view.contains(pos)),
            None => state.cursor,
        };
        let Some(position) = position else {
            return;
        };
        let row = state.source_row(position);
        match drag::quietly_over(ui, response, |carried| accept(carried, row)) {
            Some(over) if over.dropped => out.dropped = Some((over.carried, row)),
            Some(_) => out.taking = Some(position),
            None => {}
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn header(
        &self,
        ui: &mut Ui,
        id: Id,
        bar: Rect,
        list: Rect,
        left: f32,
        state: &mut TableState,
        fitting: &dyn Fn(&Ui, usize, &TableState) -> f32,
        out: &mut Happened,
    ) {
        let p = Palette::of(ui);
        let mut ui = ui.new_child(
            UiBuilder::new()
                .scope_id(id.with("header"))
                .max_rect(bar)
                .accessibility_role(Role::Row),
        );
        // The line that shows where a column goes is as high as the table.
        let whole = ui.painter().with_clip_rect(bar.union(list));
        ui.shrink_clip_rect(bar);
        describe(ui.ctx(), id.with("header"), bar, |node| {
            node.set_row_index(0)
        });
        let painter = ui.painter().clone();
        painter.rect_filled(bar, 0.0, p.bar);
        if state.moving.is_some()
            && (take_key(ui.ctx(), Modifiers::NONE, Key::Escape) > 0
                || !ui.input(|input| input.pointer.primary_down() || input.pointer.any_released()))
        {
            state.moving = None;
        }
        let mut x = left;
        let mut swap = None;
        // First the columns, then the handles, so the handles are on top.
        for (place, &index) in state.columns.clone().iter().enumerate() {
            let column = &self.columns[index];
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
                let move_by = Modifiers::ALT | Modifiers::SHIFT;
                if take_key(ctx, move_by, Key::ArrowRight) > 0 {
                    swap = Some((place, place + 2));
                } else if take_key(ctx, move_by, Key::ArrowLeft) > 0 && place > 0 {
                    swap = Some((place, place - 1));
                }
                if rect.left() < bar.left() || rect.right() > bar.right() {
                    // Tab can reach a column that is scrolled away.
                    state.sideways = f64::from((rect.left() - left).max(0.0));
                    ui.ctx().request_repaint();
                }
            }
            let sense = if column.sortable {
                Sense::click_and_drag()
            } else {
                Sense::FOCUSABLE | Sense::DRAG
            };
            let response = ui.interact(rect, column_id, sense);
            let sort = state.sort.filter(|sort| sort.column == index);
            let enabled = ui.is_enabled();
            response.widget_info(|| WidgetInfo::labeled(Role::ColumnHeader, enabled, column.name));
            ui.ctx().accesskit_node_builder(column_id, |node| {
                node.set_column_index(place);
                if let Some(sort) = sort {
                    node.set_sort_direction(if sort.descending {
                        SortDirection::Descending
                    } else {
                        SortDirection::Ascending
                    });
                }
            });
            if response.clicked() && column.sortable {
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
            if response.drag_started_by(PointerButton::Primary)
                && let Some(press) = ui.input(|input| input.pointer.press_origin())
            {
                state.moving = Some((index, press.x - rect.left()));
            }
            if !ui.is_rect_visible(rect) {
                continue;
            }
            let moved = state.moving.is_some_and(|(moving, _)| moving == index);
            if moved || response.hovered() && column.sortable {
                painter.rect_filled(rect, 0.0, p.button_hover);
            }
            title(&painter, rect, column, sort, p);
            if focused {
                focus_ring(&ui, rect);
            }
        }
        if let Some((index, grab)) = state.moving
            && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            && let Some(place) = state.columns.iter().position(|&column| column == index)
        {
            // The gap closest to the pointer.
            let mut edges = vec![left];
            for &column in &state.columns {
                edges.push(edges.last().copied().unwrap_or(left) + state.widths[column]);
            }
            let away = |edge: f32| (edge - pos.x).abs();
            let gap = (0..edges.len())
                .min_by(|&a, &b| away(edges[a]).total_cmp(&away(edges[b])))
                .unwrap_or(place);
            let stays = gap == place || gap == place + 1;
            if ui.input(|input| input.pointer.primary_released()) {
                state.moving = None;
                if !stays {
                    swap = Some((place, gap));
                }
            } else {
                ui.set_cursor_icon(CursorIcon::Grabbing);
                let past = (pos.x - bar.right()).max(0.0) - (bar.left() - pos.x).max(0.0);
                if past != 0.0 {
                    let time = ui.input(|input| input.stable_dt).min(0.1);
                    state.sideways += f64::from(past.clamp(-60.0, 60.0) * 8.0 * time);
                    ui.request_repaint();
                }
                let size = vec2(state.widths[index], bar.height());
                let ghost = Rect::from_min_size(pos2(pos.x - grab, bar.top()), size);
                painter.rect_filled(ghost, 0.0, p.button_hover);
                let line = Stroke::new(1.0, p.accent);
                painter.rect_stroke(ghost, 0.0, line, StrokeKind::Inside);
                title(&painter, ghost, &self.columns[index], None, p);
                if !stays {
                    let x = edges[gap].clamp(bar.left() + 1.0, bar.right() - 1.0);
                    let height = bar.top()..=list.bottom();
                    whole.vline(x, height, Stroke::new(2.0, p.accent));
                }
            }
        }
        let mut x = left;
        for &index in &state.columns.clone() {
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
                state.widths[index] = fitting(&ui, index, state);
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
        if let Some((_, sorting)) = &state.sorting {
            let right = egui::lerp(bar.x_range(), sorting.progress());
            painter.hline(bar.left()..=right, y - 0.5, Stroke::new(2.0, p.accent));
        }
        if let Some((from, gap)) = swap.filter(|&(_, gap)| gap <= state.columns.len()) {
            let index = state.columns.remove(from);
            state
                .columns
                .insert(if gap > from { gap - 1 } else { gap }, index);
            // The cell the keyboard is in moves along.
            state.place = state
                .columns
                .iter()
                .position(|&column| Some(column) == out.column)
                .unwrap_or(state.place);
            out.layout_changed = true;
            ui.request_repaint();
        }
    }

    /// Wide enough for the name and for the rows around the ones that show.
    fn fitting_width<S: TableSource>(
        &self,
        ui: &Ui,
        column: usize,
        state: &TableState,
        source: &S,
    ) -> f32 {
        let measure = |text: String, font| width_of(ui, text, font);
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
        let mut given = None;
        for position in rows.visible.clone() {
            let row = state.source_row(position);
            let rect = rows.rect(position);
            let row_id = id.with(("row", row));
            let selected = state.selection.contains(row);
            let mut row_ui = ui.new_child(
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

            let painter = &row_ui.painter().clone();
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
            for (place, &index) in state.columns.clone().iter().enumerate() {
                let column = &self.columns[index];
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
                let response = row_ui.interact(cell, cell_id, Sense::hover());
                let problem = source.problem(row, index);
                let changeable = self.editable && enabled && source.can_edit(row, index);
                describe(row_ui.ctx(), cell_id, cell, |node| {
                    node.set_role(Role::GridCell);
                    node.set_label(text.as_ref());
                    if let Some(problem) = &problem {
                        node.set_description(problem.text.as_str());
                    }
                    node.set_column_index(place);
                    node.set_row_index(position + 1);
                    if changeable {
                        node.add_action(Action::SetValue);
                    }
                });
                if changeable && let Some(text) = asked_text(ui, cell_id) {
                    given = Some((position, place, text));
                }
                let current = state.cursor == Some(position) && state.place == place;
                if self.editable && current {
                    out.cursor_node = Some(cell_id);
                    if focused {
                        let line = Stroke::new(2.0, p.focus);
                        painter.rect_stroke(cell, 0.0, line, StrokeKind::Inside);
                    }
                }
                let typed_in = state
                    .editing
                    .as_ref()
                    .is_some_and(|editing| (editing.row, editing.column) == (row, index));
                if typed_in {
                    let mut cell_ui = row_ui.new_child(UiBuilder::new().max_rect(cell));
                    edit_cell(&mut cell_ui, cell_id, column.name, state, source, out);
                    continue;
                }
                if let Some(problem) = problem {
                    let color = if problem.error { p.error } else { p.warning };
                    let mark = cell.with_max_x(cell.left() + 3.0).shrink2(vec2(0.0, 2.0));
                    painter.rect_filled(mark, 0.0, color);
                    response.on_hover_text(problem.text);
                }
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
            if out.taking == Some(position) {
                let line = Stroke::new(2.0, p.accent);
                painter.rect_stroke(rect, 0.0, line, StrokeKind::Inside);
            } else if focused && state.cursor == Some(position) {
                painter.rect_stroke(rect, 0.0, Stroke::new(1.0, p.focus), StrokeKind::Inside);
            }
        }
        if let Some(pulling) = state.pulling.as_ref().filter(|pulling| pulling.under_way)
            && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
        {
            pulling.band.paint(ui, rows, left, pos);
        }
        if let Some(position) = asked {
            state.move_to(position, Modifiers::NONE);
            out.selection_changed = true;
            out.take_focus = true;
        }
        if let Some((position, place, text)) = given {
            let (row, column) = (state.source_row(position), state.columns[place]);
            let wrong = source.check(row, column, &text).is_err();
            if state.editing.is_some() {
                finish_edit(state, source, true, out);
            }
            if wrong {
                // The field opens with the text and says why it cannot be.
                state.edit(source, row, column);
                if let Some(editing) = &mut state.editing {
                    editing.text = text;
                }
                out.edit_shown = true;
                ui.request_repaint();
            } else if out.change.is_none() && text != source.edit_text(row, column) {
                out.change = Some(CellChange { row, column, text });
            }
        }
    }
}

/// The new text that a screen reader gives a cell.
fn asked_text(ui: &Ui, cell: Id) -> Option<String> {
    ui.input(|input| {
        let requests = input.accesskit_action_requests(cell, Action::SetValue);
        let text = requests.filter_map(|request| match &request.data {
            Some(ActionData::Value(text)) => Some(text.to_string()),
            Some(ActionData::NumericValue(number)) => Some(number.to_string()),
            _ => None,
        });
        text.last()
    })
}

#[derive(Default)]
struct Happened {
    selection_changed: bool,
    layout_changed: bool,
    activated: Option<usize>,
    cursor_node: Option<Id>,
    reveal: Option<usize>,
    take_focus: bool,
    change: Option<CellChange>,
    edit_shown: bool,
    drag_started: bool,
    dropped: Option<(Carried, usize)>,
    /// The row that would take what is dragged, counted as it shows.
    taking: Option<usize>,
    under_pointer: Option<usize>,
    /// The source column the keyboard is in.
    column: Option<usize>,
}

fn width_of(ui: &Ui, text: String, font: egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text, font, egui::Color32::PLACEHOLDER)
        .size()
        .x
}

/// The name of a column and the arrow of the sorting.
fn title(
    painter: &egui::Painter,
    rect: Rect,
    column: &Column<'_>,
    sort: Option<Sort>,
    p: &Palette,
) {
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
        arrow.paint(painter, at, p.text_weak);
        text.max.x -= 14.0;
    }
    let galley = elided(painter, column.name, body_medium(), p.text, text.width());
    let at = match column.align {
        Align::Max => text.right() - galley.size().x,
        Align::Center => text.center().x - galley.size().x / 2.0,
        Align::Min => text.left(),
    };
    text_at(painter, at, rect.center().y, galley);
}

/// The text field in a cell.
fn edit_cell<S: TableSource>(
    ui: &mut Ui,
    cell_id: Id,
    name: &str,
    state: &mut TableState,
    source: &S,
    out: &mut Happened,
) {
    let Some(editing) = &mut state.editing else {
        return;
    };
    out.edit_shown = true;
    let field_id = cell_id.with("edit");
    // The click that opened the field would take the keyboard away from it
    // again, so it waits for the next frame.
    let clicked = ui.input(|input| input.pointer.any_click());
    if clicked && !editing.started {
        ui.request_repaint();
    } else if !editing.started {
        editing.started = true;
        select_all(ui, field_id, &editing.text);
        ui.memory_mut(|memory| memory.request_focus(field_id));
    }
    let (row, column) = (editing.row, editing.column);
    // Tab goes to the next cell, not to the next control.
    let (tab, back) = if ui.memory(|memory| memory.has_focus(field_id)) {
        let ctx = ui.ctx();
        (
            take_key(ctx, Modifiers::NONE, Key::Tab) > 0,
            take_key(ctx, Modifiers::SHIFT, Key::Tab) > 0,
        )
    } else {
        (false, false)
    };
    let wrong = source.check(row, column, &editing.text).err();
    let outcome = TextField::new(name)
        .id(field_id)
        .keep_tab()
        .invalid(wrong.as_deref())
        .show(ui, &mut editing.text);
    let onwards = tab || back;
    if !outcome.response.lost_focus() && !onwards {
        return;
    }
    let wrong = source.check(row, column, &editing.text).is_err();
    let (enter, escape) = ui.input(|input| {
        (
            input.key_pressed(Key::Enter),
            input.key_pressed(Key::Escape),
        )
    });
    if wrong && (enter || onwards) {
        // It stays open and says why.
        ui.memory_mut(|memory| memory.request_focus(field_id));
        return;
    }
    finish_edit(state, source, !escape, out);
    if onwards && let Some((row, column)) = state.next_cell(source, back) {
        // Its field takes the keyboard, in this frame if it comes further down.
        state.edit(source, row, column);
        ui.request_repaint();
    } else if enter || escape || onwards {
        // The keyboard goes back to the table.
        out.take_focus = true;
    }
}

fn finish_edit<S: TableSource>(state: &mut TableState, source: &S, keep: bool, out: &mut Happened) {
    let Some(editing) = state.editing.take() else {
        return;
    };
    let Editing {
        row, column, text, ..
    } = editing;
    if keep
        && row < source.row_count()
        && text != source.edit_text(row, column)
        && source.check(row, column, &text).is_ok()
    {
        out.change = Some(CellChange { row, column, text });
    }
}

fn keyboard<S: TableSource>(
    ui: &Ui,
    state: &mut TableState,
    source: &S,
    page: usize,
    editable: bool,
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
    let sideways = take_key(ctx, Modifiers::NONE, Key::ArrowRight) as isize
        - take_key(ctx, Modifiers::NONE, Key::ArrowLeft) as isize;
    if editable && sideways != 0 {
        let last = state.columns.len().saturating_sub(1);
        state.place = state.place.saturating_add_signed(sideways).min(last);
        state.reveal_cell = true;
    } else {
        state.sideways += sideways as f64 * 40.0;
    }
    if drag::picks_up(ctx) && !state.selection.is_empty() {
        out.drag_started = true;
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
        if editable && take_key(ctx, Modifiers::NONE, Key::F2) > 0 {
            // This cell, or else the first one of the row that can change.
            let row = state.source_row(position);
            let current = state.columns.get(state.place).into_iter();
            let column = current
                .chain(&state.columns)
                .copied()
                .find(|&column| source.can_edit(row, column));
            if let Some(column) = column {
                state.edit(source, row, column);
            }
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

impl Table<'_> {
    #[expect(clippy::too_many_arguments)]
    fn pointer<S: TableSource>(
        &self,
        ui: &Ui,
        response: &Response,
        rows: &Rows,
        left: f32,
        state: &mut TableState,
        source: &S,
        out: &mut Happened,
    ) {
        let Some(pos) = ui.input(|input| input.pointer.interact_pos()) else {
            state.pulling = None;
            return;
        };
        let on_rows = response.contains_pointer() && rows.view.contains(pos);
        let position = rows.at(pos.y).filter(|_| on_rows);
        out.under_pointer = position;
        let modifiers = ui.input(|input| input.modifiers);
        let (primary, secondary) = ui.input(|input| {
            (
                input.pointer.button_pressed(PointerButton::Primary),
                input.pointer.button_pressed(PointerButton::Secondary),
            )
        });
        if (primary || secondary) && on_rows {
            response.request_focus();
            state.pressed = None;
            state.pulling = None;
            let before = state.selection.clone();
            let selected =
                position.is_some_and(|at| state.selection.contains(state.source_row(at)));
            // A drag takes hold of the icon and the name.
            let on_name = |position: usize, state: &TableState| {
                let before = state.columns.iter().take_while(|&&column| column != 0);
                let start = left + before.map(|&column| state.widths[column]).sum::<f32>();
                let row = state.source_row(position);
                let icon = source.icon(row).map_or(0.0, |_| size::ICON + space::S);
                let name = width_of(ui, source.cell(row, 0).into_owned(), body());
                let wide = (PADDING + icon + name).min(state.widths[0]);
                (start..start + wide).contains(&pos.x)
            };
            let grabbed = primary
                && self.drag_rows
                && !modifiers.shift
                && position.is_some_and(|at| selected || on_name(at, state));
            if let Some(position) = position {
                if self.editable
                    && let Some(place) = state.place_at(left, pos.x)
                {
                    state.place = place;
                }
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
            } else if primary && !modifiers.any() && !state.selection.is_empty() {
                state.selection.clear();
                out.selection_changed = true;
            }
            if primary {
                state.grabbed = grabbed;
                state.pulling = (!grabbed).then(|| Pulling {
                    band: Band::new(rows, left, pos),
                    base: if modifiers.command || modifiers.shift {
                        state.selection.clone()
                    } else {
                        RowSet::default()
                    },
                    before,
                    rows: 0..0,
                    under_way: false,
                });
            }
        }
        if response.clicked()
            && let Some(position) = state.pressed.take()
        {
            state.move_to(position, Modifiers::NONE);
            out.selection_changed = true;
        }
        if response.drag_started_by(PointerButton::Primary) && std::mem::take(&mut state.grabbed) {
            state.pressed = None;
            out.drag_started = true;
        }
        if response.double_clicked()
            && !modifiers.any()
            && let Some(position) = position
        {
            let column = state.columns.get(state.place).copied();
            let row = state.source_row(position);
            let column = column.filter(|&column| self.editable && source.can_edit(row, column));
            if let Some(column) = column {
                state.edit(source, row, column);
            } else {
                out.activated = Some(position);
            }
        }
        self.pull(response, rows, pos, state, out);
    }

    /// Selects what the rectangle covers.
    fn pull(
        &self,
        response: &Response,
        rows: &Rows,
        pos: egui::Pos2,
        state: &mut TableState,
        out: &mut Happened,
    ) {
        let Some(mut pulling) = state.pulling.take() else {
            return;
        };
        if !response.dragged_by(PointerButton::Primary) {
            // Not yet, or not any more.
            if response.is_pointer_button_down_on() {
                state.pulling = Some(pulling);
            }
            return;
        }
        pulling.under_way = true;
        state.pressed = None;
        let now = pulling.band.rows(rows, pos);
        if now != pulling.rows {
            state.selection.clone_from(&pulling.base);
            if state.order.is_empty() {
                state.selection.insert_range(now.clone());
            } else {
                for position in now.clone() {
                    state.selection.insert(state.source_row(position));
                }
            }
            if !now.is_empty() {
                // The keyboard goes on from the far end.
                let (first, last) = (now.start, now.end - 1);
                let up = pulling.band.starts_below(rows, pos);
                let ends = if up { (first, last) } else { (last, first) };
                (state.cursor, state.anchor) = (Some(ends.0), Some(ends.1));
            }
            pulling.rows = now;
            out.selection_changed = true;
        }
        state.pulling = Some(pulling);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

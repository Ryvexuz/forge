//! Scrolling over very long lists.
//!
//! egui scrolls with 32-bit positions. At a million rows of 22 points that is
//! too coarse: rows would jump by whole points. [`RowScroll`] keeps the
//! position in 64 bits and only ever works out the rows that show.

use std::ops::Range;

use egui::accesskit::{Action, Orientation, Role};
use egui::{Id, Rect, Response, Sense, Ui, UiBuilder, WidgetInfo, pos2};

use super::{load, store};
use crate::theme::{Palette, size};

/// How far a long list is scrolled.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RowScroll {
    /// Points above the first visible row.
    pub offset: f64,
    /// A row to bring into view on the next frame.
    target: Option<usize>,
}

impl RowScroll {
    /// Scrolls just far enough to show this row on the next frame.
    pub fn reveal(&mut self, row: usize) {
        self.target = Some(row);
    }
}

/// Scrolls while something is dragged to the upper or lower edge.
pub(crate) fn scroll_at_edges(ui: &Ui, area: Rect, edge: f32, scroll: &mut RowScroll) {
    let Some(pointer) = ui.input(|input| input.pointer.latest_pos()) else {
        return;
    };
    let above = (area.top() + edge - pointer.y).max(0.0);
    let below = (pointer.y - (area.bottom() - edge)).max(0.0);
    let speed = (below - above).clamp(-60.0, 60.0) * 20.0;
    if speed != 0.0 {
        let time = ui.input(|input| input.stable_dt).min(0.1);
        scroll.offset += f64::from(speed * time);
        ui.request_repaint();
    }
}

/// Where the rows of the current frame are.
#[derive(Clone, Debug)]
pub struct Rows {
    /// The area rows are drawn in, without the scroll bar.
    pub view: Rect,
    /// Height of a row: a whole number of pixels.
    pub height: f32,
    /// Rows that show at least in part.
    pub visible: Range<usize>,
    offset: f64,
    count: usize,
    pixel: f32,
}

impl Rows {
    pub fn rect(&self, row: usize) -> Rect {
        let top = row as f64 * f64::from(self.height) - self.offset;
        let top = self.view.top() + ((top as f32) / self.pixel).round() * self.pixel;
        Rect::from_min_max(
            pos2(self.view.left(), top),
            pos2(self.view.right(), top + self.height),
        )
    }

    /// The row at a height on the screen, if there is one.
    pub fn at(&self, y: f32) -> Option<usize> {
        let row = (f64::from(y - self.view.top()) + self.offset) / f64::from(self.height);
        (row >= 0.0 && (row as usize) < self.count).then_some(row as usize)
    }

    /// Points from the top of the first row to a height on the screen.
    pub(crate) fn below_top(&self, y: f32) -> f64 {
        f64::from(y - self.view.top()) + self.offset
    }

    /// The rows that touch a part of the list, in points from its top.
    pub(crate) fn between(&self, top: f64, bottom: f64) -> Range<usize> {
        let height = f64::from(self.height);
        // Below 0 becomes 0.
        let first = (top / height) as usize;
        let last = if bottom < 0.0 {
            0
        } else {
            (bottom / height) as usize + 1
        };
        first.min(self.count)..last.min(self.count)
    }

    /// Rows that fit on one page.
    pub fn page(&self) -> usize {
        ((self.view.height() / self.height) as usize).max(1)
    }
}

/// Shows the visible part of a list of `count` equally high rows in `rect`.
///
/// The wheel scrolls while the pointer is over the list. `add` gets an area cut
/// to the visible part.
pub fn show_rows<R>(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    scroll: &mut RowScroll,
    count: usize,
    height: f32,
    add: impl FnOnce(&mut Ui, &Rows) -> R,
) -> R {
    let pixel = 1.0 / ui.pixels_per_point();
    let height = (height / pixel).round() * pixel;
    let total = count as f64 * f64::from(height);
    let needs_bar = total > f64::from(rect.height());
    let view = if needs_bar {
        rect.with_max_x(rect.right() - size::SCROLLBAR)
    } else {
        rect
    };
    let page = f64::from(view.height());

    if ui.rect_contains_pointer(rect) && needs_bar {
        ui.input_mut(|input| {
            scroll.offset -= f64::from(input.smooth_scroll_delta.y);
            input.smooth_scroll_delta.y = 0.0;
        });
    }
    if let Some(row) = scroll.target.take() {
        let top = row as f64 * f64::from(height);
        if top < scroll.offset {
            scroll.offset = top;
        } else if top + f64::from(height) > scroll.offset + page {
            scroll.offset = top + f64::from(height) - page;
        }
    }
    if needs_bar {
        let bar = rect.with_min_x(view.right());
        scrollbar(
            ui,
            id.with("vertical bar"),
            bar,
            Orientation::Vertical,
            &mut scroll.offset,
            total,
        );
    }
    scroll.offset = scroll.offset.clamp(0.0, (total - page).max(0.0));

    let first = (scroll.offset / f64::from(height)) as usize;
    let last = ((scroll.offset + page) / f64::from(height)).ceil() as usize;
    let rows = Rows {
        view,
        height,
        visible: first.min(count)..last.min(count),
        offset: scroll.offset,
        count,
        pixel,
    };
    let mut child = ui.new_child(UiBuilder::new().id_salt(id.with("rows")).max_rect(view));
    child.shrink_clip_rect(view);
    add(&mut child, &rows)
}

/// A scroll bar. The part shown is as long as `bar`, out of `total` points.
pub fn scrollbar(
    ui: &mut Ui,
    id: Id,
    bar: Rect,
    orientation: Orientation,
    offset: &mut f64,
    total: f64,
) -> Response {
    let vertical = orientation == Orientation::Vertical;
    // The keyboard scrolls through the list itself, so Tab skips the bar.
    let response = ui.interact(bar, id, Sense::CLICK | Sense::DRAG);
    let (start, length) = if vertical {
        (bar.top(), bar.height())
    } else {
        (bar.left(), bar.width())
    };
    let page = f64::from(length);
    let range = (total - page).max(0.0);
    *offset = offset.clamp(0.0, range);
    let handle = (page / total * page).clamp(24.0_f64.min(page), page) as f32;
    let travel = (length - handle).max(1.0);
    let handle_start = |offset: f64| {
        if range > 0.0 {
            start + (offset / range) as f32 * travel
        } else {
            start
        }
    };

    if response.is_pointer_button_down_on()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let along = if vertical { pointer.y } else { pointer.x };
        if ui.input(|input| input.pointer.any_pressed()) {
            // Outside the handle, jump so the handle is under the pointer.
            let top = handle_start(*offset);
            let grab = if (top..=top + handle).contains(&along) {
                along - top
            } else {
                handle / 2.0
            };
            store(ui, id, grab);
        }
        let grab: f32 = load(ui, id);
        *offset = f64::from((along - grab - start) / travel) * range;
    }
    for (action, direction) in [
        (Action::ScrollDown, 1.0),
        (Action::ScrollUp, -1.0),
        (Action::ScrollRight, 1.0),
        (Action::ScrollLeft, -1.0),
    ] {
        let count = ui.input(|input| input.num_accesskit_action_requests(id, action));
        *offset += count as f64 * direction * page;
    }
    *offset = offset.clamp(0.0, range);

    response.widget_info(|| WidgetInfo::new(Role::ScrollBar));
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_orientation(orientation);
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(range);
        node.set_numeric_value(*offset);
        if vertical {
            node.add_action(Action::ScrollUp);
            node.add_action(Action::ScrollDown);
        } else {
            node.add_action(Action::ScrollLeft);
            node.add_action(Action::ScrollRight);
        }
    });

    let p = Palette::of(ui);
    let color = if response.is_pointer_button_down_on() {
        p.text_weak
    } else if response.hovered() {
        p.control_border
    } else {
        p.control_border.gamma_multiply(0.6)
    };
    let top = handle_start(*offset);
    let handle_rect = if vertical {
        Rect::from_min_max(
            pos2(bar.left() + 2.0, top + 1.0),
            pos2(bar.right() - 2.0, top + handle - 1.0),
        )
    } else {
        Rect::from_min_max(
            pos2(top + 1.0, bar.top() + 2.0),
            pos2(top + handle - 1.0, bar.bottom() - 2.0),
        )
    };
    ui.painter().rect_filled(handle_rect, 3.0, color);
    response
}

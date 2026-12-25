//! Selecting by pulling a rectangle over a list.

use std::ops::Range;

use egui::{Pos2, Rect, Stroke, StrokeKind, Ui, pos2};

use super::scroll::Rows;
use crate::theme::Palette;

/// The corner where the rectangle began. It scrolls along with the rows.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Band {
    x: f32,
    y: f64,
}

impl Band {
    /// `left` is where the content starts, which sideways scrolling moves.
    pub(crate) fn new(rows: &Rows, left: f32, pos: Pos2) -> Self {
        Self {
            x: pos.x - left,
            y: rows.below_top(pos.y),
        }
    }

    /// Its upper and lower edge, in points from the top of the first row.
    pub(crate) fn height(&self, rows: &Rows, pos: Pos2) -> (f64, f64) {
        let end = rows.below_top(pos.y);
        (self.y.min(end), self.y.max(end))
    }

    /// Its left and right edge, in points from where the content starts.
    pub(crate) fn width(&self, left: f32, pos: Pos2) -> (f32, f32) {
        let end = pos.x - left;
        (self.x.min(end), self.x.max(end))
    }

    /// The rows it covers when the pointer is at `pos`.
    pub(crate) fn rows(&self, rows: &Rows, pos: Pos2) -> Range<usize> {
        let (top, bottom) = self.height(rows, pos);
        rows.between(top, bottom)
    }

    /// Whether the pointer went up from where it began.
    pub(crate) fn starts_below(&self, rows: &Rows, pos: Pos2) -> bool {
        self.y > rows.below_top(pos.y)
    }

    /// The rectangle on the screen, not cut to the list.
    pub(crate) fn rect(&self, rows: &Rows, left: f32, pos: Pos2) -> Rect {
        // The corner can be a million rows away.
        let y = (self.y - rows.below_top(rows.view.top())).clamp(-1e5, 1e5) as f32;
        Rect::from_two_pos(pos2(left + self.x, rows.view.top() + y), pos)
    }

    pub(crate) fn paint(&self, ui: &Ui, rows: &Rows, left: f32, pos: Pos2) {
        let p = Palette::of(ui);
        let rect = self.rect(rows, left, pos).intersect(rows.view);
        ui.painter()
            .rect_filled(rect, 0.0, p.accent.gamma_multiply(0.18));
        let line = Stroke::new(1.0, p.accent);
        ui.painter()
            .rect_stroke(rect, 0.0, line, StrokeKind::Inside);
    }
}

//! A plane without edges to put boxes on, such as the nodes of a graph: how much of it shows, and
//! how the mouse moves over it.

use egui::epaint::RectShape;
use egui::{Color32, Painter, PointerButton, Pos2, Rect, Response, Ui, Vec2, pos2, vec2};

use crate::kept::Kept;
use crate::theme::Palette;

const ZOOMS: [f32; 2] = [0.2, 2.5];
/// Points of smooth scrolling that make the board e times as large.
const WHEEL: f32 = 260.0;

#[derive(Clone, Debug)]
pub struct Board {
    /// What is in the middle.
    centre: Pos2,
    zoom: f32,
    pans: bool,
    dots: Kept<Dots>,
}

/// All that the picture of the dots depends on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Dots {
    area: Rect,
    start: Pos2,
    spacing: f32,
    color: Color32,
}

impl Default for Board {
    fn default() -> Self {
        Self {
            centre: Pos2::ZERO,
            zoom: 1.0,
            pans: false,
            dots: Kept::default(),
        }
    }
}

impl Board {
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Whether somebody is moving it right now.
    pub fn pans(&self) -> bool {
        self.pans
    }

    pub fn to_screen(&self, area: Rect, at: Pos2) -> Pos2 {
        area.center() + (at - self.centre) * self.zoom
    }

    pub fn to_board(&self, area: Rect, at: Pos2) -> Pos2 {
        self.centre + (at - area.center()) / self.zoom
    }

    /// Something on the board as it is on the screen.
    pub fn rect(&self, area: Rect, rect: Rect) -> Rect {
        Rect::from_min_size(self.to_screen(area, rect.min), rect.size() * self.zoom)
    }

    /// Brings all of this into view.
    pub fn frame(&mut self, area: Rect, all: Rect) {
        self.pans = false;
        if all.is_positive() {
            let room = area.size() / (all.size() + vec2(80.0, 80.0));
            self.zoom = room.min_elem().clamp(ZOOMS[0], 1.0);
            self.centre = all.center();
        }
    }

    /// The wheel zooms, and the middle and right buttons move the board. `busy` is while something
    /// else is dragged.
    pub fn look_around(&mut self, ui: &Ui, area: Rect, back: &Response, busy: bool) {
        let (scroll, zoom, at, held, by, released) = ui.input(|input| {
            let pointer = &input.pointer;
            (
                input.smooth_scroll_delta.y,
                input.zoom_delta(),
                pointer.latest_pos(),
                pointer.middle_down() || pointer.secondary_down(),
                pointer.delta(),
                pointer.any_released(),
            )
        });
        let inside = ui.rect_contains_pointer(area);
        if let Some(at) = at.filter(|_| inside) {
            let factor = zoom * (scroll / WHEEL).exp();
            if (factor - 1.0).abs() > 1e-4 {
                let under = self.to_board(area, at);
                self.zoom = (self.zoom * factor).clamp(ZOOMS[0], ZOOMS[1]);
                self.centre += under - self.to_board(area, at);
            }
        }
        self.pans |= back.drag_started_by(PointerButton::Middle)
            || back.drag_started_by(PointerButton::Secondary)
            || (inside && !busy && ui.input(|i| i.pointer.middle_down()));
        if self.pans {
            if held {
                self.centre -= by / self.zoom;
            }
            self.pans = held && !released;
        }
    }

    /// Dots at multiples of `grid`, or fewer where they would be too close. There are thousands, so
    /// their triangles are kept until something about them changes.
    pub fn dots(&mut self, painter: &Painter, area: Rect, p: &Palette, grid: f32) {
        let mut step = grid;
        while step * self.zoom < 18.0 {
            step *= 2.0;
        }
        let first = self.to_board(area, area.min) / step;
        let first = pos2(first.x.floor(), first.y.floor()) * step;
        let dots = Dots {
            area,
            start: self.to_screen(area, first),
            spacing: step * self.zoom,
            color: p.border.gamma_multiply(0.8),
        };
        self.dots.paint(painter, dots, |tessellator, mesh| {
            let columns = (area.width() / dots.spacing) as usize + 2;
            let rows = (area.height() / dots.spacing) as usize + 2;
            for (x, y) in (0..columns).flat_map(|x| (0..rows).map(move |y| (x, y))) {
                let at = dots.start + vec2(x as f32, y as f32) * dots.spacing;
                let dot = Rect::from_center_size(at, Vec2::splat(1.5));
                tessellator.tessellate_rect(&RectShape::filled(dot, 0.0, dots.color), mesh);
            }
        });
    }
}

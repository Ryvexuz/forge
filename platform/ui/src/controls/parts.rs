//! The list of everything in a document: headings that fold, with a button
//! that adds something, and lines that can be chosen and dragged.

use egui::accesskit::Role;
use egui::{Align2, Rect, Response, Sense, Stroke, StrokeKind, Ui, WidgetInfo, vec2};

use super::button::Button;
use super::property::section_heading;
use crate::Icon;
use crate::theme::{Palette, RADIUS, body, size, small};

/// One line. It says what it is and whether it is chosen.
pub fn line(ui: &mut Ui, icon: Icon, kind: &str, name: &str, tail: &str, on: bool) -> Response {
    let size = vec2(ui.available_width(), size::CONTROL);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{kind} {name}")));
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_selected(on));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let p = Palette::of(ui);
    let painter = ui.painter().with_clip_rect(rect);
    let ink = if on { p.on_selection } else { p.text };
    if on {
        painter.rect_filled(rect, RADIUS, p.selection);
    } else if response.hovered() {
        painter.rect_filled(rect, RADIUS, p.row_hover);
    }
    if response.has_focus() {
        let ring = Stroke::new(1.0, p.focus);
        painter.rect_stroke(rect, RADIUS, ring, StrokeKind::Inside);
    }
    let middle = rect.left_center();
    let place = Rect::from_center_size(middle + vec2(20.0, 0.0), vec2(14.0, 14.0));
    icon.paint(&painter, place, ink);
    let at = middle + vec2(34.0, 0.0);
    painter.text(at, Align2::LEFT_CENTER, name, body(), ink);
    if !tail.is_empty() {
        let weak = if on { ink } else { p.text_weak };
        let at = rect.right_center() - vec2(6.0, 0.0);
        painter.text(at, Align2::RIGHT_CENTER, tail, small(), weak);
    }
    response
}

/// A heading with a button that adds something. Returns whether the lines
/// below show, and the button.
pub fn heading(ui: &mut Ui, title: &str, add: &str) -> (bool, Response) {
    let id = ui.scope_id().with(title);
    let mut open = ui.data(|data| data.get_temp(id)).unwrap_or(true);
    let top = ui.cursor().left_top();
    let width = ui.available_width();
    open = section_heading(ui, title, open);
    ui.data_mut(|data| data.insert_temp(id, open));
    let area = Rect::from_min_size(top + vec2(width - 22.0, 2.0), vec2(20.0, 20.0));
    let button = ui.put(area, Button::icon_only(Icon::Plus, add).size(20.0));
    (open, button)
}

//! A button with a name and a line about it, for start pages and choices that
//! need a word of explanation.

use egui::accesskit::Role;
use egui::{Response, Sense, Ui, Vec2, Widget, WidgetInfo, pos2, vec2};

use super::{describe, elided, focus_ring, text_at};
use crate::Icon;
use crate::theme::{Palette, RADIUS, body_medium, size, small, space};

/// How high every card is.
pub const HEIGHT: f32 = 44.0;

/// Takes the whole width it gets.
#[must_use = "add it with ui.add(..)"]
pub struct Card<'a> {
    name: &'a str,
    about: &'a str,
    icon: Icon,
}

impl<'a> Card<'a> {
    pub fn new(icon: Icon, name: &'a str, about: &'a str) -> Self {
        Self { name, about, icon }
    }
}

impl Widget for Card<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let p = Palette::of(ui);
        let enabled = ui.is_enabled();
        let space = vec2(ui.available_width(), HEIGHT);
        let (rect, response) = ui.allocate_exact_size(space, Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, self.name));
        describe(ui.ctx(), response.id, rect, |node| {
            node.set_description(self.about.to_owned());
        });
        if !ui.is_rect_visible(rect) {
            return response;
        }
        let fill = if response.is_pointer_button_down_on() {
            p.button_pressed
        } else if response.hovered() {
            p.button_hover
        } else {
            p.button
        };
        let (ink, weak) = if enabled {
            (p.text, p.text_weak)
        } else {
            (p.text_disabled, p.text_disabled)
        };
        let painter = ui.painter();
        painter.rect_filled(rect, RADIUS, fill);
        let middle = rect.center().y;
        let icon = egui::Rect::from_center_size(
            pos2(rect.left() + space::L + size::ICON / 2.0, middle),
            Vec2::splat(size::ICON),
        );
        self.icon.paint(painter, icon, ink);
        let left = icon.right() + space::L;
        let width = rect.right() - space::M - left;
        let name = elided(painter, self.name, body_medium(), ink, width);
        text_at(painter, left, middle - 9.0, name);
        let about = elided(painter, self.about, small(), weak, width);
        text_at(painter, left, middle + 9.0, about);
        if response.has_focus() {
            focus_ring(ui, rect);
        }
        response
    }
}

//! Buttons: with text, with an icon, or both.

use egui::accesskit::Role;
use egui::{Color32, Response, Sense, Stroke, StrokeKind, Ui, Vec2, Widget, WidgetInfo, vec2};

use super::{Edit, Outcome, elided, focus_ring, text_at};
use crate::theme::{Palette, RADIUS, body, size, space};
use crate::{Icon, Shortcut};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonKind {
    #[default]
    Normal,
    /// The one action a dialog wants you to take.
    Primary,
    /// No background until the pointer is on it. For toolbars and rows.
    Flat,
}

/// A push button. It always has a name, even when only its icon shows.
#[must_use = "add it with ui.add"]
pub struct Button<'a> {
    name: &'a str,
    icon: Option<Icon>,
    show_text: bool,
    kind: ButtonKind,
    selected: Option<bool>,
    shortcut: Option<Shortcut>,
    hint: Option<&'a str>,
    min_width: f32,
    size: f32,
}

impl<'a> Button<'a> {
    pub fn new(name: &'a str) -> Self {
        Self {
            name,
            icon: None,
            show_text: true,
            kind: ButtonKind::Normal,
            selected: None,
            shortcut: None,
            hint: None,
            min_width: 0.0,
            size: size::CONTROL,
        }
    }

    /// Only the icon shows. The name is said by screen readers and shown when
    /// the pointer rests on the button.
    pub fn icon_only(icon: Icon, name: &'a str) -> Self {
        Self {
            icon: Some(icon),
            show_text: false,
            kind: ButtonKind::Flat,
            ..Self::new(name)
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn kind(mut self, kind: ButtonKind) -> Self {
        self.kind = kind;
        self
    }

    /// Makes it a switch that is on or off.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }

    /// Shown in the tooltip. Pressing the key is up to [`crate::CommandSet`].
    pub fn shortcut(mut self, shortcut: Option<Shortcut>) -> Self {
        self.shortcut = shortcut;
        self
    }

    /// A sentence for the tooltip.
    pub fn hint(mut self, hint: &'a str) -> Self {
        self.hint = Some(hint);
        self
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    /// Height in points, and width too when only the icon shows.
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }
}

impl Widget for Button<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let p = Palette::of(ui);
        let enabled = ui.is_enabled();
        let selected = self.selected == Some(true);

        let text_width = if self.show_text {
            ui.painter()
                .layout_no_wrap(self.name.to_owned(), body(), Color32::PLACEHOLDER)
                .size()
                .x
                .ceil()
        } else {
            0.0
        };
        let icon_width = self.icon.map_or(0.0, |_| size::ICON);
        let gap = if self.icon.is_some() && self.show_text {
            space::S
        } else {
            0.0
        };
        let padding = if self.show_text { 10.0 } else { 3.0 };
        let natural = (text_width + icon_width + gap + 2.0 * padding)
            .max(self.min_width)
            .max(self.size);
        let width = if self.show_text {
            natural.min(ui.available_width().max(self.size))
        } else {
            natural
        };
        let (rect, response) = ui.allocate_exact_size(vec2(width, self.size), Sense::click());
        response.widget_info(|| match self.selected {
            Some(on) => WidgetInfo::selected(Role::Button, enabled, on, self.name),
            None => WidgetInfo::labeled(Role::Button, enabled, self.name),
        });

        if ui.is_rect_visible(rect) {
            let pressed = response.is_pointer_button_down_on();
            let hovered = response.hovered();
            let fill = match (self.kind, enabled) {
                (ButtonKind::Primary, true) if pressed => p.primary_pressed,
                (ButtonKind::Primary, true) if hovered => p.primary_hover,
                (ButtonKind::Primary, true) => p.primary,
                (_, true) if selected && !pressed => p.selection,
                (_, true) if pressed => p.button_pressed,
                (_, true) if hovered => p.button_hover,
                (ButtonKind::Flat, _) => Color32::TRANSPARENT,
                (_, true) => p.button,
                (_, false) => p.panel,
            };
            let ink = if !enabled {
                p.text_disabled
            } else if self.kind == ButtonKind::Primary {
                p.on_primary
            } else if selected && !pressed {
                p.on_selection
            } else {
                p.text
            };
            ui.painter().rect_filled(rect, RADIUS, fill);
            if self.kind != ButtonKind::Flat && !enabled {
                ui.painter().rect_stroke(
                    rect,
                    RADIUS,
                    Stroke::new(1.0, p.border),
                    StrokeKind::Inside,
                );
            }

            let content = icon_width + gap + text_width;
            let mut x = rect.center().x - content.min(rect.width() - 2.0 * padding) / 2.0;
            if let Some(icon) = self.icon {
                let icon_rect = egui::Rect::from_min_size(
                    egui::pos2(x, rect.center().y - size::ICON / 2.0),
                    Vec2::splat(size::ICON),
                );
                icon.paint(ui.painter(), icon_rect, ink);
                x += icon_width + gap;
            }
            if self.show_text {
                let galley = elided(
                    ui.painter(),
                    self.name,
                    body(),
                    ink,
                    rect.right() - padding - x + 0.5,
                );
                text_at(ui.painter(), x, rect.center().y, galley);
            }
            if response.has_focus() {
                if self.kind == ButtonKind::Primary || selected {
                    // A blue ring would vanish on a blue button.
                    ui.painter().rect_stroke(
                        rect.shrink(2.0),
                        RADIUS,
                        Stroke::new(1.0, ink),
                        StrokeKind::Inside,
                    );
                }
                focus_ring(ui, rect);
            }
        }

        let title = match (self.show_text, self.shortcut) {
            (true, None) => String::new(),
            (true, Some(shortcut)) => shortcut.text(),
            (false, None) => self.name.to_owned(),
            (false, Some(shortcut)) => format!("{} ({})", self.name, shortcut.text()),
        };
        let tooltip = match (title.is_empty(), self.hint) {
            (true, None) => return response,
            (true, Some(hint)) => hint.to_owned(),
            (false, None) => title,
            (false, Some(hint)) => format!("{title}\n{hint}"),
        };
        response
            .on_hover_text(&tooltip)
            .on_disabled_hover_text(&tooltip)
    }
}

/// A check box for one or several objects. When they differ it shows a dash,
/// and a click switches them all on.
pub fn checkbox(ui: &mut Ui, name: &str, values: &mut [bool]) -> Outcome {
    checkbox_with(ui, name, values, true)
}

/// Like [`checkbox`], but the name may be left out of the picture when it is
/// already written next to it.
pub fn checkbox_with(ui: &mut Ui, name: &str, values: &mut [bool], show_name: bool) -> Outcome {
    let p = Palette::of(ui);
    let enabled = ui.is_enabled();
    let on = values.iter().filter(|&&v| v).count();
    let mixed = on != 0 && on != values.len();
    let ink = if enabled { p.text } else { p.text_disabled };
    let galley = show_name.then(|| {
        elided(
            ui.painter(),
            name,
            body(),
            ink,
            ui.available_width() - size::ICON - 10.0,
        )
    });
    let width = size::ICON
        + galley
            .as_ref()
            .map_or(0.0, |g| space::S + 2.0 + g.size().x.ceil() + 4.0);
    let (rect, response) = ui.allocate_exact_size(vec2(width, size::CONTROL), Sense::click());
    let clicked = response.clicked() && !values.is_empty();
    if clicked {
        let value = mixed || on == 0;
        values.fill(value);
    }
    let on = !values.is_empty() && values.iter().all(|&v| v);
    let mixed = mixed && !clicked;
    response.widget_info(|| {
        let mut info = WidgetInfo::labeled(Role::CheckBox, enabled, name);
        info.selected = (!mixed).then_some(on);
        info
    });

    if ui.is_rect_visible(rect) {
        let scale = ui.pixels_per_point();
        let snap = |v: f32| (v * scale).round() / scale;
        let box_rect = egui::Rect::from_min_size(
            egui::pos2(snap(rect.left()), snap(rect.center().y - 7.0)),
            Vec2::splat(14.0),
        );
        let filled = on || mixed;
        let (fill, outline) = match (filled, enabled) {
            (true, true) if response.hovered() => (p.primary_hover, p.primary_hover),
            (true, true) => (p.primary, p.primary),
            (false, true) if response.hovered() => (p.button_hover, p.control_border),
            (false, true) => (p.field, p.control_border),
            (_, false) => (p.panel, p.border),
        };
        ui.painter().rect(
            box_rect,
            RADIUS,
            fill,
            Stroke::new(1.0, outline),
            StrokeKind::Inside,
        );
        let mark = if enabled {
            p.on_primary
        } else {
            p.text_disabled
        };
        if mixed {
            Icon::Minus.paint(ui.painter(), box_rect.shrink(1.0), mark);
        } else if on {
            Icon::Check.paint(ui.painter(), box_rect, mark);
        }
        if let Some(galley) = galley {
            text_at(
                ui.painter(),
                box_rect.right() + space::S + 2.0,
                rect.center().y,
                galley,
            );
        }
        if response.has_focus() {
            // Around the box, which stands flush with the controls above it.
            focus_ring(ui, rect.with_min_x(rect.left() - 4.0));
        }
    }
    Outcome {
        response,
        edit: Edit::instant_if(clicked),
    }
}

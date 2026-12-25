//! Picking one of a few named options.

use egui::accesskit::Role;
use egui::{Key, Modifiers, Popup, ScrollArea, Sense, Stroke, StrokeKind, Ui, WidgetInfo, vec2};

use super::number::same;
use super::{Edit, Outcome, elided, focus_ring, keep_keys, take_key, text_at};
use crate::Icon;
use crate::theme::{Palette, RADIUS, body, size};

/// A drop-down list for one or several objects.
///
/// Up and Down change the value without opening the list; Enter opens it. In
/// the list, arrow keys move and Enter picks.
pub fn choice(
    ui: &mut Ui,
    name: &str,
    options: &[&str],
    values: &mut [usize],
    width: f32,
) -> Outcome {
    let p = Palette::of(ui);
    let enabled = ui.is_enabled() && !options.is_empty();
    let (rect, response) = ui.allocate_exact_size(vec2(width, size::CONTROL), Sense::click());
    let id = response.id;
    let popup = Popup::default_response_id(&response);
    let open = Popup::is_id_open(ui.ctx(), popup);
    let current = same(values).then(|| values[0]);
    let mut picked = None;

    if response.has_focus() && !open && enabled {
        keep_keys(ui, id, false, true, false);
        let ctx = ui.ctx();
        let steps = take_key(ctx, Modifiers::NONE, Key::ArrowDown) as i64
            - take_key(ctx, Modifiers::NONE, Key::ArrowUp) as i64;
        if steps != 0 {
            let last = options.len() as i64 - 1;
            let next = current.map_or(0, |at| (at as i64 + steps).clamp(0, last));
            picked = Some(next as usize);
        }
        if take_key(ctx, Modifiers::ALT, Key::ArrowDown) > 0 {
            Popup::open_id(ctx, popup);
        }
    }

    let text = current
        .and_then(|at| options.get(at).copied())
        .unwrap_or(if values.is_empty() { "" } else { "Mixed" });
    response.widget_info(|| {
        let mut info = WidgetInfo::labeled(Role::ComboBox, enabled, name);
        info.current_text_value = Some(text.to_owned());
        info
    });
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_expanded(open);
        node.set_has_popup(egui::accesskit::HasPopup::Listbox);
    });

    if ui.is_rect_visible(rect) {
        let (fill, ink) = if !enabled {
            (p.panel, p.text_disabled)
        } else if open || response.is_pointer_button_down_on() {
            (p.button_pressed, p.text)
        } else if response.hovered() {
            (p.button_hover, p.text)
        } else {
            (p.button, p.text)
        };
        ui.painter().rect(
            rect,
            RADIUS,
            fill,
            Stroke::new(1.0, if enabled { fill } else { p.border }),
            StrokeKind::Inside,
        );
        let arrow = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 12.0, rect.center().y),
            egui::Vec2::splat(12.0),
        );
        Icon::ChevronDown.paint(ui.painter(), arrow, if enabled { p.text_weak } else { ink });
        let ink = if current.is_none() && enabled {
            p.text_weak
        } else {
            ink
        };
        let galley = elided(ui.painter(), text, body(), ink, rect.width() - 28.0);
        text_at(ui.painter(), rect.left() + 8.0, rect.center().y, galley);
        if response.has_focus() {
            focus_ring(ui, rect);
        }
    }

    if enabled {
        Popup::menu(&response)
            .width(rect.width())
            .gap(2.0)
            .accessible_name(name)
            .show(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    let width = rect.width().max(widest(ui, options)) - 10.0;
                    for (index, option) in options.iter().enumerate() {
                        let on = current == Some(index);
                        let item = list_item(ui, option, on, width);
                        if on && !open {
                            item.scroll_to_me(None);
                            item.request_focus();
                        }
                        if item.clicked() {
                            picked = Some(index);
                            ui.close();
                            response.request_focus();
                        }
                    }
                });
            });
        if open {
            ui.ctx()
                .accesskit_node_builder(popup, |node| node.set_role(Role::ListBox));
        }
    }

    let changed = picked.is_some_and(|new| values.iter().any(|&value| value != new));
    if let Some(new) = picked {
        values.fill(new);
    }
    Outcome {
        response,
        edit: Edit::instant_if(changed),
    }
}

fn widest(ui: &Ui, options: &[&str]) -> f32 {
    let widths = options.iter().map(|option| {
        let galley =
            ui.painter()
                .layout_no_wrap((*option).to_owned(), body(), egui::Color32::PLACEHOLDER);
        galley.size().x.ceil()
    });
    widths.fold(0.0, f32::max) + 40.0
}

fn list_item(ui: &mut Ui, text: &str, selected: bool, width: f32) -> egui::Response {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(width, size::CONTROL), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::ListBoxOption, true, text));
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_selected(selected));
    if ui.is_rect_visible(rect) {
        let lit = response.hovered() || response.has_focus();
        let ink = if lit { p.on_selection } else { p.text };
        if lit {
            ui.painter().rect_filled(rect, RADIUS, p.selection);
        }
        if selected {
            let mark = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 12.0, rect.center().y),
                egui::Vec2::splat(14.0),
            );
            Icon::Check.paint(ui.painter(), mark, ink);
        }
        let galley = elided(ui.painter(), text, body(), ink, rect.width() - 30.0);
        text_at(ui.painter(), rect.left() + 24.0, rect.center().y, galley);
    }
    response
}

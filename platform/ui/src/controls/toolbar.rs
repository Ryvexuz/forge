//! Toolbars built from commands.

use egui::accesskit::Role;
use egui::{Layout, Ui, vec2};

use super::button::{Button, ButtonKind};
use super::describe;
use super::menu::{MenuEntry, menu_button};
use crate::Icon;
use crate::commands::{Command, CommandSet};
use crate::theme::{Palette, size};

#[derive(Clone, Copy, Debug)]
pub enum ToolbarItem {
    /// A command by its icon, with its name in the tooltip.
    Icon(&'static str),
    /// A command by its icon and name.
    Text(&'static str),
    Separator,
}

const GAP: f32 = 2.0;
const BUTTON: f32 = 26.0;

/// Shows a row of commands. What does not fit goes into a menu at the end.
/// Returns the command that was picked.
pub fn toolbar(
    ui: &mut Ui,
    name: &str,
    commands: &mut CommandSet,
    items: &[ToolbarItem],
) -> Option<&'static str> {
    let mut picked = None;
    let available = ui.available_width();
    let widths: Vec<f32> = items
        .iter()
        .map(|item| width(ui, commands, *item))
        .collect();
    let all: f32 = widths.iter().map(|w| w + GAP).sum();
    let mut shown = items.len();
    if all > available {
        let mut used = BUTTON + GAP;
        shown = widths
            .iter()
            .take_while(|&&width| {
                used += width + GAP;
                used <= available
            })
            .count();
    }

    let builder = egui::UiBuilder::new()
        .id_salt(name)
        .layout(Layout::left_to_right(egui::Align::Center))
        .accessibility_role(Role::Toolbar)
        .accessibility_label(name);
    let mut rest = Vec::new();
    let height = size::BAR - 2.0;
    let (_, rect) = ui.allocate_space(vec2(available.min(all), height));
    ui.scope_builder(builder.max_rect(rect), |ui| {
        describe(ui.ctx(), ui.unique_id(), rect, |_| {});
        ui.spacing_mut().item_spacing.x = GAP;
        for (index, item) in items.iter().enumerate() {
            let hidden = index >= shown;
            match *item {
                ToolbarItem::Separator if hidden => rest.push(MenuEntry::Separator),
                ToolbarItem::Separator => {
                    let (_, rect) = ui.allocate_space(vec2(9.0, size::CONTROL));
                    let x = ui.painter().round_to_pixel_center(rect.center().x);
                    ui.painter().vline(
                        x,
                        rect.y_range().shrink(2.0),
                        egui::Stroke::new(1.0, Palette::of(ui).border),
                    );
                }
                ToolbarItem::Icon(id) | ToolbarItem::Text(id) => {
                    let Some(command) = commands.get(id) else {
                        debug_assert!(false, "the toolbar names an unknown command: {id}");
                        continue;
                    };
                    if hidden {
                        rest.push(MenuEntry::Command(id));
                    } else {
                        let with_text = matches!(item, ToolbarItem::Text(_));
                        let button = button(command, with_text);
                        if ui.add_enabled(command.enabled, button).clicked() {
                            picked = Some(id);
                        }
                    }
                }
            }
        }
        while matches!(rest.first(), Some(MenuEntry::Separator)) {
            rest.remove(0);
        }
        if !rest.is_empty()
            && let Some(id) = menu_button(ui, Icon::More, "More tools", commands, &rest)
        {
            picked = Some(id);
        }
    });
    if let Some(id) = picked {
        commands.note_used(id);
    }
    picked
}

fn button(command: &Command, with_text: bool) -> Button<'_> {
    let icon = command.icon.unwrap_or(Icon::Settings);
    let mut button = if with_text {
        Button::new(&command.title)
            .icon(icon)
            .kind(ButtonKind::Flat)
    } else {
        Button::icon_only(icon, &command.title)
    }
    .shortcut(command.shortcut)
    .size(BUTTON);
    if let Some(on) = command.checked {
        button = button.selected(on);
    }
    button
}

fn width(ui: &Ui, commands: &CommandSet, item: ToolbarItem) -> f32 {
    match item {
        ToolbarItem::Separator => 9.0,
        ToolbarItem::Icon(_) => BUTTON,
        ToolbarItem::Text(id) => commands.get(id).map_or(0.0, |command| {
            ui.painter()
                .layout_no_wrap(
                    command.title.clone(),
                    crate::theme::body(),
                    egui::Color32::PLACEHOLDER,
                )
                .size()
                .x
                .ceil()
                + size::ICON
                + 24.0
        }),
    }
}

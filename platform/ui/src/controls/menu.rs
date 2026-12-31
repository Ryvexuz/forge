//! Menus built from commands.

use egui::accesskit::Role;
use egui::containers::menu::{MenuBar, MenuState, SubMenu};
use egui::{Id, Key, Modifiers, Popup, Response, Sense, Ui, WidgetInfo, vec2};

use super::{describe, elided, focus_ring, load, store, take_key, text_at};
use crate::commands::{Command, CommandSet};
use crate::theme::{Palette, RADIUS, body, size};
use crate::{Icon, Shortcut};

/// One line of a menu.
#[derive(Clone, Debug)]
pub enum MenuEntry {
    /// The id of a command.
    Command(&'static str),
    Separator,
    Submenu(Menu),
}

#[derive(Clone, Debug)]
pub struct Menu {
    pub title: &'static str,
    pub entries: Vec<MenuEntry>,
}

impl Menu {
    pub fn new(title: &'static str, entries: impl IntoIterator<Item = MenuEntry>) -> Self {
        Self {
            title,
            entries: entries.into_iter().collect(),
        }
    }
}

/// Shows a menu bar. Returns the command that was picked.
///
/// Alt or F10 puts the keyboard on the bar. Then the arrow keys move and Enter
/// picks.
pub fn menu_bar(ui: &mut Ui, commands: &mut CommandSet, menus: &[Menu]) -> Option<&'static str> {
    let mut picked = None;
    let bar = ui.scope_id().with("menu bar");
    let wants_focus = take_key(ui.ctx(), Modifiers::NONE, Key::F10) > 0;
    let builder = egui::UiBuilder::new()
        .id_salt("menu bar")
        .accessibility_role(Role::MenuBar)
        .accessibility_label("Main menu");
    ui.scope_builder(builder, |ui| {
        MenuBar::new().ui(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let mut titles: Vec<Response> = Vec::new();
            let mut open = None;
            for (index, menu) in menus.iter().enumerate() {
                let title = menu_title(ui, menu.title);
                if index == 0 && wants_focus {
                    title.request_focus();
                }
                let popup = Popup::default_response_id(&title);
                // With one menu open, the pointer opens its neighbours.
                let other_open: Option<egui::Id> = ui.data(|data| data.get_temp(bar));
                if title.hovered()
                    && other_open
                        .is_some_and(|other| other != popup && Popup::is_id_open(ui.ctx(), other))
                {
                    Popup::open_id(ui.ctx(), popup);
                }
                Popup::menu(&title)
                    .gap(1.0)
                    .accessible_name(menu.title)
                    .show(|ui| {
                        menu_body(ui, commands, &menu.entries, &mut picked);
                    });
                if Popup::is_id_open(ui.ctx(), popup) {
                    open = Some(index);
                    ui.data_mut(|data| data.insert_temp(bar, popup));
                }
                titles.push(title);
            }
            // Left and Right change to the next menu.
            if let Some(open) = open
                && !titles.is_empty()
            {
                let step = ui.input(|input| {
                    i64::from(input.key_pressed(Key::ArrowRight))
                        - i64::from(input.key_pressed(Key::ArrowLeft))
                });
                let in_submenu = SUBMENU_USED.with(|used| used.replace(false));
                if step != 0 && !in_submenu {
                    let count = titles.len() as i64;
                    let next = (open as i64 + step).rem_euclid(count) as usize;
                    Popup::open_id(ui.ctx(), Popup::default_response_id(&titles[next]));
                    titles[next].request_focus();
                }
            }
        });
        describe(ui.ctx(), ui.unique_id(), ui.min_rect(), |_| {});
    });
    if let Some(id) = picked {
        commands.note_used(id);
    }
    picked
}

thread_local! {
    /// Set when Left or Right was meant for a submenu in this frame.
    static SUBMENU_USED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn menu_title(ui: &mut Ui, title: &str) -> Response {
    let p = Palette::of(ui);
    let galley = ui
        .painter()
        .layout_no_wrap(title.to_owned(), body(), p.text);
    let (rect, response) = ui.allocate_exact_size(
        vec2(galley.size().x.ceil() + 16.0, size::CONTROL),
        Sense::click(),
    );
    let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&response));
    response.widget_info(|| WidgetInfo::labeled(Role::MenuItem, true, title));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_expanded(open);
        node.set_has_popup(egui::accesskit::HasPopup::Menu);
    });
    if open {
        ui.painter().rect_filled(rect, RADIUS, p.button);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, RADIUS, p.button_hover);
    }
    text_at(ui.painter(), rect.left() + 8.0, rect.center().y, galley);
    if response.has_focus() {
        focus_ring(ui, rect);
    }
    response
}

/// Shows a menu for the thing `response` belongs to on a right click, or with
/// the menu key and Shift+F10 when it has the keyboard.
pub fn context_menu(
    response: &Response,
    commands: &mut CommandSet,
    entries: &[MenuEntry],
) -> Option<&'static str> {
    let mut picked = None;
    let ctx = &response.ctx;
    let by_key = response.has_focus() && take_key(ctx, Modifiers::SHIFT, Key::F10) > 0;
    let popup = Popup::default_response_id(response);
    let entered = popup.with("entered");
    if by_key {
        Popup::open_id(ctx, popup);
        ctx.data_mut(|data| data.insert_temp(entered, false));
    }
    // Most things have no open menu, and need nothing more.
    if !response.secondary_clicked() && !Popup::is_id_open(ctx, popup) {
        return None;
    }
    let menu = Popup::context_menu(response);
    // The place of a click is remembered. Without one the menu was opened with
    // the keyboard: it goes below the control and takes the keyboard.
    let keyboard = !response.secondary_clicked()
        && Popup::is_id_open(ctx, popup)
        && Popup::position_of_id(ctx, popup).is_none();
    let menu = if keyboard {
        menu.at_position(response.rect.left_bottom())
    } else {
        menu
    };
    menu.show(|ui| {
        let first = menu_body(ui, commands, entries, &mut picked);
        // In its first frame a menu is only measured.
        if keyboard && !ui.is_sizing_pass() && !load::<bool>(ui, entered) {
            store(ui, entered, true);
            if let Some(first) = first {
                ui.memory_mut(|memory| memory.request_focus(first));
            }
        }
    });
    if keyboard && !Popup::is_id_open(ctx, popup) {
        response.request_focus();
    }
    if let Some(id) = picked {
        commands.note_used(id);
    }
    picked
}

/// Returns the first line that can be picked.
fn menu_body(
    ui: &mut Ui,
    commands: &CommandSet,
    entries: &[MenuEntry],
    picked: &mut Option<&'static str>,
) -> Option<Id> {
    let mut first = None;
    ui.spacing_mut().item_spacing.y = 0.0;
    let width = entries
        .iter()
        .map(|entry| match entry {
            MenuEntry::Command(id) => commands.get(id).map_or(0.0, |command| {
                item_width(ui, &command.title, command.shortcut)
            }),
            MenuEntry::Submenu(menu) => item_width(ui, menu.title, None),
            MenuEntry::Separator => 0.0,
        })
        .fold(160.0, f32::max);
    for entry in entries {
        match entry {
            MenuEntry::Command(id) => {
                let Some(command) = commands.get(id) else {
                    debug_assert!(false, "the menu names an unknown command: {id}");
                    continue;
                };
                let response = menu_item(ui, command, width);
                if first.is_none() && command.enabled {
                    first = Some(response.id);
                }
                if response.clicked() {
                    *picked = Some(command.id);
                    ui.close();
                }
            }
            MenuEntry::Separator => {
                let (_, rect) = ui.allocate_space(vec2(width, 9.0));
                let y = ui.painter().round_to_pixel_center(rect.center().y);
                ui.painter().hline(
                    rect.x_range(),
                    y,
                    egui::Stroke::new(1.0, Palette::of(ui).border),
                );
            }
            MenuEntry::Submenu(menu) => {
                let response = submenu_item(ui, menu.title, width);
                first = first.or(Some(response.id));
                let was_open = submenu_is_open(ui, &response);
                if response.has_focus() || was_open {
                    let used = ui.input(|input| {
                        input.key_pressed(Key::ArrowRight) || input.key_pressed(Key::ArrowLeft)
                    });
                    if used {
                        SUBMENU_USED.with(|flag| flag.set(true));
                    }
                }
                SubMenu::new().show(ui, &response, |ui| {
                    if ui.input(|input| input.key_pressed(Key::ArrowLeft)) {
                        SUBMENU_USED.with(|flag| flag.set(true));
                    }
                    menu_body(ui, commands, &menu.entries, picked);
                });
            }
        }
    }
    first
}

fn submenu_is_open(ui: &Ui, response: &Response) -> bool {
    let id = SubMenu::id_from_widget_id(response.id);
    MenuState::from_ui(ui, |state, _| state.open_item == Some(id))
}

const TEXT_LEFT: f32 = 28.0;

fn item_width(ui: &Ui, title: &str, shortcut: Option<Shortcut>) -> f32 {
    let width = |text: String| {
        ui.painter()
            .layout_no_wrap(text, body(), egui::Color32::PLACEHOLDER)
            .size()
            .x
            .ceil()
    };
    let shortcut = shortcut.map_or(0.0, |shortcut| width(shortcut.text()) + 24.0);
    TEXT_LEFT + width(title.to_owned()) + shortcut + 28.0
}

struct Line<'a> {
    title: &'a str,
    icon: Option<Icon>,
    checked: Option<bool>,
    right: String,
    submenu: bool,
    role: Role,
}

fn menu_item(ui: &mut Ui, command: &Command, width: f32) -> Response {
    let role = if command.checked.is_some() {
        Role::MenuItemCheckBox
    } else {
        Role::MenuItem
    };
    let line = Line {
        title: &command.title,
        icon: command.icon,
        checked: command.checked,
        right: command.shortcut.map(|s| s.text()).unwrap_or_default(),
        submenu: false,
        role,
    };
    ui.add_enabled_ui(command.enabled, |ui| draw_line(ui, &line, width))
        .inner
}

fn submenu_item(ui: &mut Ui, title: &str, width: f32) -> Response {
    let line = Line {
        title,
        icon: None,
        checked: None,
        right: String::new(),
        submenu: true,
        role: Role::MenuItem,
    };
    draw_line(ui, &line, width)
}

fn draw_line(ui: &mut Ui, line: &Line<'_>, width: f32) -> Response {
    let p = Palette::of(ui);
    let enabled = ui.is_enabled();
    let (rect, response) = ui.allocate_exact_size(vec2(width, size::CONTROL + 2.0), Sense::click());
    response.widget_info(|| match line.checked {
        Some(on) => WidgetInfo::selected(line.role, enabled, on, line.title),
        None => WidgetInfo::labeled(line.role, enabled, line.title),
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        if !line.right.is_empty() {
            node.set_keyboard_shortcut(line.right.as_str());
        }
        if line.submenu {
            node.set_has_popup(egui::accesskit::HasPopup::Menu);
        }
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let open = line.submenu && submenu_is_open(ui, &response);
    let lit = enabled && (response.hovered() || response.has_focus() || open);
    let (ink, weak) = if !enabled {
        (p.text_disabled, p.text_disabled)
    } else if lit {
        (p.on_selection, p.on_selection)
    } else {
        (p.text, p.text_weak)
    };
    let painter = ui.painter();
    if lit {
        painter.rect_filled(rect, RADIUS, p.selection);
    }
    let mark = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 14.0, rect.center().y),
        egui::Vec2::splat(size::ICON),
    );
    if line.checked == Some(true) {
        Icon::Check.paint(painter, mark, ink);
    } else if let Some(icon) = line.icon {
        icon.paint(painter, mark, weak);
    }
    let title = elided(painter, line.title, body(), ink, rect.width() - TEXT_LEFT);
    text_at(painter, rect.left() + TEXT_LEFT, rect.center().y, title);
    if !line.right.is_empty() {
        let galley = painter.layout_no_wrap(line.right.clone(), body(), weak);
        text_at(
            painter,
            rect.right() - 10.0 - galley.size().x,
            rect.center().y,
            galley,
        );
    }
    if line.submenu {
        let arrow = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 12.0, rect.center().y),
            egui::Vec2::splat(12.0),
        );
        Icon::ChevronRight.paint(painter, arrow, weak);
    }
    response
}

/// A plain button that opens a menu, for places without a menu bar.
pub fn menu_button(
    ui: &mut Ui,
    icon: Icon,
    name: &str,
    commands: &mut CommandSet,
    entries: &[MenuEntry],
) -> Option<&'static str> {
    let mut picked = None;
    let response = ui.add(super::button::Button::icon_only(icon, name));
    Popup::menu(&response)
        .accessible_name(name)
        .show(|ui| menu_body(ui, commands, entries, &mut picked));
    if let Some(id) = picked {
        commands.note_used(id);
    }
    picked
}

//! The command palette: every command, by name, from the keyboard.

use egui::accesskit::Role;
use egui::{Area, Context, Id, Modal, vec2};

use super::search::{Entry, SearchList};
use crate::commands::CommandSet;
use crate::theme::{Palette, RADIUS_LARGE};

/// Opens over everything else. Keep one for the whole window.
#[derive(Clone, Debug, Default)]
pub struct CommandPalette {
    open: bool,
    opened_now: bool,
    query: String,
}

impl CommandPalette {
    pub fn open(&mut self) {
        self.open = true;
        self.opened_now = true;
        self.query.clear();
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Shows the palette if it is open. Returns the command that was picked.
    ///
    /// Commands used lately come first. Escape or a click outside closes it.
    pub fn show(&mut self, ctx: &Context, commands: &mut CommandSet) -> Option<&'static str> {
        if !self.open {
            return None;
        }
        let id = Id::unique("studio command palette");
        let p = Palette::of_visuals(&ctx.global_style().visuals);
        let width = (ctx.content_rect().width() - 40.0).clamp(200.0, 560.0);
        let area: Area = Modal::default_area(id)
            .anchor(egui::Align2::CENTER_TOP, vec2(0.0, 72.0))
            .role(Role::Dialog)
            .accessible_name("Commands");
        let mut picked = None;
        let modal = Modal::new(id)
            .area(area)
            .backdrop_color(p.scrim)
            .frame(
                egui::Frame::new()
                    .fill(p.panel)
                    .stroke(egui::Stroke::new(1.0, p.border))
                    .corner_radius(RADIUS_LARGE)
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(8),
            )
            .show(ctx, |ui| {
                ui.set_width(width);
                let list: Vec<_> = commands.iter().collect();
                let entries: Vec<_> = list
                    .iter()
                    .map(|command| Entry {
                        text: &command.title,
                        detail: &command.category,
                        right: command.shortcut.map(|s| s.text()).unwrap_or_default(),
                        icon: match command.checked {
                            Some(true) => Some(crate::Icon::Check),
                            _ => command.icon,
                        },
                        enabled: command.enabled,
                    })
                    .collect();
                let field = id.with("query");
                if self.opened_now {
                    ui.memory_mut(|memory| memory.request_focus(field));
                    // The first frame only measures. A field nobody can see
                    // cannot keep the focus.
                    self.opened_now = ui.is_sizing_pass();
                }
                let search = SearchList {
                    name: "Search commands",
                    hint: "Type a command",
                    rows: 12,
                };
                let found = search.show(ui, field, &mut self.query, &entries, |index| {
                    commands
                        .recency(list[index].id)
                        .map_or(0, |place| 12 - place as i32)
                });
                picked = found.picked.map(|index| list[index].id);
            });
        if modal.should_close() || picked.is_some() {
            self.open = false;
        }
        if let Some(id) = picked {
            commands.note_used(id);
        }
        picked
    }
}

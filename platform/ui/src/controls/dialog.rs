//! Dialogs that have to be answered before work goes on.

use egui::accesskit::Role;
use egui::{Context, Id, Key, Layout, Modal, Modifiers, Ui};

use super::button::{Button, ButtonKind};
use super::take_key;
use crate::theme::{Palette, RADIUS_LARGE, heading, space};

/// How a dialog was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The button at this place in the list.
    Button(usize),
    /// Escape or the close button. Nothing should happen.
    Dismissed,
}

/// A dialog. Enter presses the main button and Escape dismisses it, unless a
/// control inside needs the key itself.
#[must_use = "show it with .show(ctx, ..)"]
pub struct Dialog<'a> {
    title: &'a str,
    /// Left to right. The last one is the main button.
    buttons: &'a [&'a str],
    main_enabled: bool,
    width: f32,
}

impl<'a> Dialog<'a> {
    /// `buttons` are listed left to right and the last one is the main button.
    /// Name them after what they do: “Delete”, not “OK”.
    pub fn new(title: &'a str, buttons: &'a [&'a str]) -> Self {
        Self {
            title,
            buttons,
            main_enabled: true,
            width: 380.0,
        }
    }

    /// Switches the main button off while something is missing.
    pub fn main_enabled(mut self, enabled: bool) -> Self {
        self.main_enabled = enabled;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// Shows the dialog in the middle of the window, over everything else.
    /// Returns an answer in the frame it is given.
    pub fn show(self, ctx: &Context, add: impl FnOnce(&mut Ui)) -> Option<Answer> {
        let id = Id::unique(("studio dialog", self.title));
        let p = Palette::of_visuals(&ctx.global_style().visuals);
        let area = Modal::default_area(id)
            .role(Role::Dialog)
            .accessible_name(self.title);
        let mut answer = None;
        let last = self.buttons.len().saturating_sub(1);
        let modal = Modal::new(id)
            .area(area)
            .backdrop_color(p.scrim)
            .frame(
                egui::Frame::new()
                    .fill(p.panel)
                    .stroke(egui::Stroke::new(1.0, p.border))
                    .corner_radius(RADIUS_LARGE)
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(16),
            )
            .show(ctx, |ui| {
                ui.set_width(self.width.min(ui.ctx().content_rect().width() - 64.0));
                ui.label(egui::RichText::new(self.title).font(heading()));
                ui.add_space(space::S);
                add(ui);
                ui.add_space(space::L);
                ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = space::M;
                    // Right to left, but Tab should follow the reading order.
                    for (index, name) in self.buttons.iter().enumerate().rev() {
                        let main = index == last;
                        let button = Button::new(name).min_width(76.0).kind(if main {
                            ButtonKind::Primary
                        } else {
                            ButtonKind::Normal
                        });
                        let response = ui.add_enabled(!main || self.main_enabled, button);
                        if response.clicked() {
                            answer = Some(Answer::Button(index));
                        }
                    }
                });
                ui.min_rect().width()
            });
        ctx.accesskit_node_builder(id, |node| node.set_modal());
        if answer.is_none() && modal.is_top_modal && !modal.any_popup_open {
            // A focused button takes Enter itself.
            let on_control =
                ctx.memory(|memory| memory.focused()).is_some() && !ctx.text_edit_focused();
            if self.main_enabled && !on_control && take_key(ctx, Modifiers::NONE, Key::Enter) > 0 {
                answer = Some(Answer::Button(last));
            } else if ctx.input(|input| input.key_pressed(Key::Escape)) {
                answer = Some(Answer::Dismissed);
            }
        }
        answer
    }
}

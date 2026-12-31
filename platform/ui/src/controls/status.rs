//! The line at the bottom of an editor that says what there is or what is chosen.

use egui::{Frame, Margin, Panel, RichText, TextStyle, Ui, WidgetText};

use crate::theme::Palette;

const MARGIN: Margin = Margin::symmetric(4, 3);

/// Call it before the content that goes above the line.
pub fn status_line(ui: &mut Ui, id: &str, text: String) {
    let p = Palette::of(ui);
    let text = WidgetText::from(RichText::new(text).color(p.text_weak));
    let room = ui.available_width() - MARGIN.sum().x;
    let text = text.into_galley(ui, None, room, TextStyle::Body);
    // A panel at the bottom gets its place before its content. Without its height, which is that of
    // the text, the margins and 1 for the line above it, the first frame would have other heights
    // than all later ones, and panels that begin with a share of the height would keep a wrong one.
    let height = text.size().y + MARGIN.sum().y + 1.0;
    Panel::bottom(id.to_owned())
        .frame(Frame::new().fill(p.bar).inner_margin(MARGIN))
        .default_size(height)
        .show(ui, |ui| ui.label(text));
}

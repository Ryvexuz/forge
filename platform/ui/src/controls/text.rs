//! Text entry, on one line or several.

use egui::TextBuffer as _;
use egui::text::{CCursor, CCursorRange, CharIndex};
use egui::{
    FontId, Id, Key, Margin, PointerButton, Response, Stroke, StrokeKind, TextEdit, Ui, vec2,
};

use super::{Edit, Outcome, focus_ring, load, store};
use crate::Icon;
use crate::input::{middle_click_paste, offer_selection};
use crate::theme::{Palette, RADIUS, body, mono, size};

/// A text field. Typing is one change: it begins with the first keystroke and
/// is committed by Enter or by leaving the field. Escape brings the old text
/// back.
///
/// On Linux, selected text can be pasted anywhere with the middle mouse button.
#[must_use = "show it with .show(ui, text)"]
pub struct TextField<'a> {
    name: &'a str,
    hint: &'a str,
    icon: Option<Icon>,
    width: Option<f32>,
    font: FontId,
    invalid: Option<&'a str>,
    id: Option<Id>,
    keep_tab: bool,
    lines: usize,
}

#[derive(Clone, Default)]
struct State {
    /// The text from before the first keystroke, while typing.
    original: Option<String>,
    /// The selection that was last offered to a middle click.
    offered: std::ops::Range<CharIndex>,
}

impl<'a> TextField<'a> {
    pub fn new(name: &'a str) -> Self {
        Self {
            name,
            hint: "",
            icon: None,
            width: None,
            font: body(),
            invalid: None,
            id: None,
            keep_tab: false,
            lines: 1,
        }
    }

    /// Shown while the field is empty.
    pub fn hint(mut self, hint: &'a str) -> Self {
        self.hint = hint;
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Defaults to all the space there is.
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// For names in code, paths and numbers.
    pub fn code(mut self) -> Self {
        self.font = mono();
        self
    }

    /// Marks the text as wrong and says why.
    pub fn invalid(mut self, reason: Option<&'a str>) -> Self {
        self.invalid = reason;
        self
    }

    pub fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }

    /// Room for so many lines, and more as they are typed. Enter begins another one, so only
    /// leaving the field ends the change.
    pub fn lines(mut self, lines: usize) -> Self {
        self.lines = lines.max(2);
        self
    }

    /// Tab does not leave the field. Whoever shows it takes the key.
    pub(crate) fn keep_tab(mut self) -> Self {
        self.keep_tab = true;
        self
    }

    pub fn show(self, ui: &mut Ui, text: &mut String) -> Outcome {
        let id = self.id.unwrap_or_else(|| ui.next_auto_id());
        let mut state: State = load(ui, id);
        let before = text.clone();
        let response = field(ui, id, text, &self, &mut state.offered);
        let mut edit = Edit::NONE;

        if response.changed() && *text != before {
            if state.original.is_none() {
                state.original = Some(before);
                edit.began = true;
            }
            edit.live = true;
        }
        if response.lost_focus()
            && let Some(original) = state.original.take()
        {
            if ui.input(|input| input.key_pressed(Key::Escape)) {
                *text = original;
                edit.cancelled = true;
            } else {
                edit.committed = true;
            }
        }
        store(ui, id, state);
        Outcome { response, edit }
    }
}

fn field(
    ui: &mut Ui,
    id: Id,
    text: &mut String,
    field: &TextField<'_>,
    offered: &mut std::ops::Range<CharIndex>,
) -> Response {
    let p = Palette::of(ui);
    let width = field.width.unwrap_or_else(|| ui.available_width());
    let height = size::CONTROL;
    let row = ui.fonts_mut(|fonts| fonts.row_height(&field.font));
    let vertical = ((height - row) / 2.0).floor().max(0.0) as i8;
    let left = if field.icon.is_some() { 24 } else { 6 };
    let color = if ui.is_enabled() {
        p.text
    } else {
        p.text_disabled
    };
    let several = field.lines > 1;
    let (edit, align) = if several {
        let edit = TextEdit::multiline(text).desired_rows(field.lines);
        (edit, egui::Align2::LEFT_TOP)
    } else {
        (TextEdit::singleline(text), egui::Align2::LEFT_CENTER)
    };
    let mut shown = edit
        .id(id)
        .font(field.font.clone())
        .text_color(color)
        .hint_text(egui::RichText::new(field.hint).color(p.text_weak))
        .desired_width(width)
        .lock_focus(field.keep_tab)
        .min_size(vec2(0.0, height))
        .align(align)
        .frame(
            egui::Frame::new()
                .fill(if ui.is_enabled() { p.field } else { p.panel })
                .corner_radius(RADIUS)
                .inner_margin(Margin {
                    left,
                    right: 6,
                    top: vertical,
                    bottom: vertical,
                }),
        )
        .show(ui);
    let mut response = shown.response.response.clone();
    if response.contains_pointer()
        && ui.is_enabled()
        && ui.input(|input| input.pointer.button_pressed(PointerButton::Middle))
        && let Some(paste) = middle_click_paste(ui.ctx())
        && let Some(pos) = response.interact_pointer_pos().or(response.hover_pos())
    {
        let paste = if several {
            paste.replace("\r\n", "\n")
        } else {
            paste.replace(['\n', '\r'], " ")
        };
        let caret = shown.galley.cursor_from_pos(pos - shown.galley_pos);
        let after = caret + text.insert_text(&paste, caret.index);
        shown
            .state
            .cursor
            .set_char_range(Some(CCursorRange::one(after)));
        shown.state.store(ui.ctx(), id);
        response.request_focus();
        response.mark_changed();
    }
    // What is selected goes to the middle button once the selection stands.
    let selected = shown
        .cursor_range
        .map(|range| range.as_sorted_char_range())
        .unwrap_or_default();
    if selected != *offered && !ui.input(|input| input.pointer.any_down()) {
        if !selected.is_empty() {
            offer_selection(ui.ctx(), text.char_range(selected.clone()).to_owned());
        }
        *offered = selected;
    }
    let response = response.accessible_name(field.name);
    let rect = response.rect;
    if ui.is_rect_visible(rect) {
        if let Some(icon) = field.icon {
            let icon_rect = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 13.0, rect.center().y),
                egui::Vec2::splat(size::ICON),
            );
            icon.paint(ui.painter(), icon_rect, p.text_weak);
        }
        if field.invalid.is_some() {
            ui.painter()
                .rect_stroke(rect, RADIUS, Stroke::new(1.5, p.error), StrokeKind::Inside);
        } else if response.has_focus() {
            focus_ring(ui, rect);
        } else {
            let hovered = response.hovered() && ui.is_enabled();
            let color = if hovered { p.control_border } else { p.border };
            ui.painter()
                .rect_stroke(rect, RADIUS, Stroke::new(1.0, color), StrokeKind::Inside);
        }
    }
    match field.invalid {
        Some(reason) => {
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_invalid(egui::accesskit::Invalid::True);
                node.set_description(reason);
            });
            response.on_hover_text(reason)
        }
        None => response,
    }
}

/// Selects everything in a text field that is about to get the focus.
pub fn select_all(ui: &Ui, id: Id, text: &str) {
    let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(CCursorRange::select_all_str(text)));
    state.store(ui.ctx(), id);
}

/// Selects this many characters at the start, with the caret behind them.
pub(crate) fn select_first(ui: &Ui, id: Id, characters: usize) {
    let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
    let range = CCursorRange::two(CCursor::new(0), CCursor::new(characters));
    state.cursor.set_char_range(Some(range));
    state.store(ui.ctx(), id);
}

/// Puts the caret behind the last character.
pub(crate) fn caret_to_end(ui: &Ui, id: Id, text: &str) {
    let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
    let all = CCursorRange::select_all_str(text);
    state
        .cursor
        .set_char_range(Some(CCursorRange::one(all.primary)));
    state.store(ui.ctx(), id);
}
